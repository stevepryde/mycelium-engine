use glam::{Vec2, Vec3};
use mycelium_api::EmptySpatialNavBackend;
use mycelium_api::prelude::*;
use mycelium_director::{
    AGENT_PIP_HEIGHT, AGENT_PIP_WIDTH, DirectorController, HoverTarget, StatusBarFlags,
};
use mycelium_ecs::{RewindRing, World};
use mycelium_protocol::LineageInfo;
use mycelium_schema::LineageId;
use mycelium_test_alloc::{CountingAllocator, count_allocations};
use sgl_2d::assets::{Assets, Texture, white_texture};
use sgl_2d::canvas::draw::DrawList;
use sgl_2d::canvas::text::TextRenderer;
use sgl_2d::ui::UiInput;

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator;

/// Build a self-contained minimal valid TrueType font mapping printable ASCII (`0x20..=0x7E`)
/// to a valid 1-contour glyph so `fontdue` / `TextRenderer` works identically on every OS/CI.
fn minimal_valid_ttf() -> Vec<u8> {
    let mut head = [0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
    // xMin..yMax
    head[36..38].copy_from_slice(&0i16.to_be_bytes());
    head[38..40].copy_from_slice(&0i16.to_be_bytes());
    head[40..42].copy_from_slice(&500i16.to_be_bytes());
    head[42..44].copy_from_slice(&700i16.to_be_bytes());
    // indexToLocFormat = 0 (short)

    let mut hhea = [0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes()); // ascender
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes()); // descender
    hhea[34..36].copy_from_slice(&2u16.to_be_bytes()); // numberOfHMetrics

    let mut maxp = [0u8; 6];
    maxp[0..4].copy_from_slice(&0x0000_5000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&2u16.to_be_bytes()); // numGlyphs

    let mut hmtx = Vec::new();
    // glyph 0
    hmtx.extend_from_slice(&500u16.to_be_bytes());
    hmtx.extend_from_slice(&0i16.to_be_bytes());
    // glyph 1
    hmtx.extend_from_slice(&500u16.to_be_bytes());
    hmtx.extend_from_slice(&50i16.to_be_bytes());

    // Simple 4-point glyph 1: (50, 0) -> (450, 0) -> (450, 700) -> (50, 700)
    let mut glyf = Vec::new();
    glyf.extend_from_slice(&1i16.to_be_bytes()); // numberOfContours
    glyf.extend_from_slice(&50i16.to_be_bytes()); // xMin
    glyf.extend_from_slice(&0i16.to_be_bytes()); // yMin
    glyf.extend_from_slice(&450i16.to_be_bytes()); // xMax
    glyf.extend_from_slice(&700i16.to_be_bytes()); // yMax
    glyf.extend_from_slice(&3u16.to_be_bytes()); // endPtsOfContours[0] = 3
    glyf.extend_from_slice(&0u16.to_be_bytes()); // instructionLength = 0
    // flags: 4 points, each with bit 0 (on-curve) = 1, 16-bit deltas (0x01)
    glyf.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
    // x deltas (i16): +50, +400, 0, -400
    glyf.extend_from_slice(&50i16.to_be_bytes());
    glyf.extend_from_slice(&400i16.to_be_bytes());
    glyf.extend_from_slice(&0i16.to_be_bytes());
    glyf.extend_from_slice(&(-400i16).to_be_bytes());
    // y deltas (i16): 0, 0, +700, 0
    glyf.extend_from_slice(&0i16.to_be_bytes());
    glyf.extend_from_slice(&0i16.to_be_bytes());
    glyf.extend_from_slice(&700i16.to_be_bytes());
    glyf.extend_from_slice(&0i16.to_be_bytes());
    while glyf.len() % 4 != 0 {
        glyf.push(0);
    }

    // loca (short format: offsets / 2): glyph 0 = [0, 0], glyph 1 = [0, glyf.len()/2]
    let glyf_words = (glyf.len() / 2) as u16;
    let mut loca = Vec::new();
    loca.extend_from_slice(&0u16.to_be_bytes());
    loca.extend_from_slice(&0u16.to_be_bytes());
    loca.extend_from_slice(&glyf_words.to_be_bytes());

    // cmap format 4 mapping 0x0020..=0x007E -> glyph 1 (and 0xFFFF sentinel)
    let mut subtable = Vec::new();
    subtable.extend_from_slice(&4u16.to_be_bytes()); // format
    subtable.extend_from_slice(&0u16.to_be_bytes()); // length placeholder
    subtable.extend_from_slice(&0u16.to_be_bytes()); // language
    subtable.extend_from_slice(&4u16.to_be_bytes()); // segCountX2 = 2 * 2
    subtable.extend_from_slice(&4u16.to_be_bytes()); // searchRange
    subtable.extend_from_slice(&1u16.to_be_bytes()); // entrySelector
    subtable.extend_from_slice(&0u16.to_be_bytes()); // rangeShift
    // endCode: 0x007E, 0xFFFF
    subtable.extend_from_slice(&0x007Eu16.to_be_bytes());
    subtable.extend_from_slice(&0xFFFFu16.to_be_bytes());
    subtable.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    // startCode: 0x0020, 0xFFFF
    subtable.extend_from_slice(&0x0020u16.to_be_bytes());
    subtable.extend_from_slice(&0xFFFFu16.to_be_bytes());
    // idDelta: maps 0x20..0x7E -> 1 via idRangeOffset=0?Wait: glyph = char + idDelta; to map all to 1 we'd need rangeOffset or 1-char segments.
    // Instead use idDelta = 0 and idRangeOffset pointing to glyphIdArray! Or even simpler: format 0 or 1-segment?
    // With idRangeOffset = 0, glyphId = (c + idDelta) % 65536; with idDelta = -(0x20 - 1) = -31, 0x20 maps to 1 and 0x21.. maps to 2 (clipped to maxp) -> let's use format 4 with idRangeOffset!
    // Actually format 4 with 2 segments + idDelta = 0 and idRangeOffset = 4 -> glyphIdArray of 95 entries of `1`:
    subtable.extend_from_slice(&0i16.to_be_bytes());
    subtable.extend_from_slice(&1i16.to_be_bytes());
    // idRangeOffset: segment 0 points 4 bytes ahead (past segment 1's u16 slot), segment 1 is 0
    subtable.extend_from_slice(&4u16.to_be_bytes());
    subtable.extend_from_slice(&0u16.to_be_bytes());
    for _ in 0x0020..=0x007Eu16 {
        subtable.extend_from_slice(&1u16.to_be_bytes());
    }
    let sub_len = subtable.len() as u16;
    subtable[2..4].copy_from_slice(&sub_len.to_be_bytes());

    let mut cmap = Vec::new();
    cmap.extend_from_slice(&0u16.to_be_bytes()); // version
    cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables
    cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID = Windows
    cmap.extend_from_slice(&1u16.to_be_bytes()); // encodingID = Unicode BMP
    cmap.extend_from_slice(&12u32.to_be_bytes()); // offset
    cmap.extend_from_slice(&subtable);

    let tables: [(&[u8; 4], &[u8]); 7] = [
        (b"cmap", &cmap),
        (b"glyf", &glyf),
        (b"head", &head),
        (b"hhea", &hhea),
        (b"hmtx", &hmtx),
        (b"loca", &loca),
        (b"maxp", &maxp),
    ];

    let header_len = 12 + tables.len() * 16;
    let mut offset = header_len;
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);

    for (tag, data) in tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

#[test]
fn normal_play_emits_zero_chrome_and_paused_shows_only_status_pill() {
    let mut assets = Assets::<Texture>::new();
    let white = white_texture(&mut assets);
    let mut text = TextRenderer::new(&minimal_valid_ttf()).expect("valid minimal TTF");
    let mut draw_list = DrawList::new();
    let mut dir = DirectorController::new(&mut assets);
    let mut world = World::new(1, 60, SimRole::Standalone);
    let ring = RewindRing::new();
    let ui_input = UiInput::default();
    let viewport = Vec2::new(960.0, 540.0);

    // 1. Normal play (`!active`, zero flags): ZERO draw commands and ZERO heap allocations!
    let allocs = count_allocations(|| {
        dir.build_hud(
            &mut text,
            &mut draw_list,
            white,
            &ui_input,
            viewport,
            StatusBarFlags::default(),
            &mut world,
            &ring,
        );
    });
    assert_eq!(allocs, 0);
    let _ = text.end_frame(&mut assets, &mut draw_list);
    assert!(
        draw_list.screen.is_empty() && draw_list.world.is_empty(),
        "normal play must emit zero draw commands"
    );
    assert!(dir.agent_pip_rect.is_none());

    // 2. Paused / compile-error state (`!active`, non-zero flags): emits ONLY the subtle bottom status pill.
    draw_list.clear();
    dir.build_hud(
        &mut text,
        &mut draw_list,
        white,
        &ui_input,
        viewport,
        StatusBarFlags {
            paused: true,
            rewound: false,
            input_locked: false,
            compile_errors: 2,
        },
        &mut world,
        &ring,
    );
    let _ = text.end_frame(&mut assets, &mut draw_list);
    // Pill is 1 rounded rect + glyph quads near the bottom of the screen (y > 490).
    assert!(!draw_list.screen.is_empty());
    assert!(draw_list.world.is_empty());
    assert!(
        draw_list.screen.iter().all(|q| q.pos.y > 490.0),
        "only bottom status pill should be emitted when Director Mode is inactive"
    );
    assert!(dir.agent_pip_rect.is_none());
}

#[test]
fn active_director_mode_renders_toolbar_pins_and_agent_pip() {
    let mut assets = Assets::<Texture>::new();
    let white = white_texture(&mut assets);
    let mut text = TextRenderer::new(&minimal_valid_ttf()).expect("valid minimal TTF");
    let mut draw_list = DrawList::new();
    let mut dir = DirectorController::new(&mut assets);
    dir.toggle_director();
    dir.show_agent_pip = true;
    dir.tuner.open = true;
    let preview = assets.insert(
        "agent-preview.png".into(),
        Texture {
            width: 240,
            height: 135,
            rgba: vec![255; 240 * 135 * 4],
        },
    );
    dir.agent_pip_texture = Some(preview);

    let mut world = World::new(2, 60, SimRole::Standalone);
    world.set_tuner(Environment3d::default());
    let mut ring = RewindRing::new();
    ring.step_and_record(&mut world);

    // Place a pin directly in front of the flycam so it projects into the viewport.
    let nav = EmptySpatialNavBackend::default();
    let pin_pos = dir
        .flycam
        .world_pos()
        .add_offset(dir.flycam.forward() * 8.0, 32.0);
    let hover = HoverTarget {
        position: pin_pos,
        normal: Vec3::Y,
        entity: None,
        lineage: LineageId::DYNAMIC,
        material: "stone".to_string(),
        distance: 8.0,
        from_gpu: false,
    };
    let pin = dir
        .deixis
        .place_pin(&hover, &nav, &|_| LineageInfo::Dynamic, None);
    assert_eq!(pin.name, "@1");

    // Paint a zone visible in front of the camera.
    dir.deixis.begin_zone_drag(
        dir.flycam
            .world_pos()
            .add_offset(Vec3::new(-2.0, 0.0, -8.0), 32.0),
    );
    dir.deixis.update_zone_drag(
        dir.flycam
            .world_pos()
            .add_offset(Vec3::new(2.0, 2.0, -12.0), 32.0),
    );
    dir.deixis.finish_zone_drag(false, 32.0);

    let viewport = Vec2::new(960.0, 540.0);
    let ui_input = UiInput::default();
    dir.build_hud(
        &mut text,
        &mut draw_list,
        white,
        &ui_input,
        viewport,
        StatusBarFlags::default(),
        &mut world,
        &ring,
    );
    let _ = text.end_frame(&mut assets, &mut draw_list);

    assert!(!draw_list.screen.is_empty());
    // Toolbar quads at top (y < 50), scrubber quads at bottom (y > 480), tuner drawer + PiP in middle.
    assert!(draw_list.screen.iter().any(|q| q.pos.y < 50.0));
    assert!(draw_list.screen.iter().any(|q| q.pos.y > 480.0));

    let pip = dir.agent_pip_rect.expect("240x135 AgentView PiP rect");
    assert_eq!(pip.size(), Vec2::new(AGENT_PIP_WIDTH, AGENT_PIP_HEIGHT));
    assert!(pip.max.x <= viewport.x && pip.max.y <= viewport.y);

    let sprite = draw_list
        .screen
        .iter()
        .find(|sprite| sprite.texture == preview)
        .expect("AgentView image in Director overlay");
    let texture = assets.get(preview).expect("AgentView texture");
    let source_size = sprite.src.map_or(
        Vec2::new(texture.width as f32, texture.height as f32),
        |rect| rect.size(),
    );
    let half_size = source_size * sprite.scale.abs() * 0.5;
    assert_eq!(sprite.pos - half_size, pip.min, "preview's top-left edge");
    assert_eq!(
        sprite.pos + half_size,
        pip.max,
        "preview's bottom-right edge"
    );
}

#[test]
fn saved_rules_are_clickable_without_blocking_the_world_after_hiding() {
    use mycelium_protocol::{AnnotationKind, DirectorAnnotation, SpatialZone};
    use winit::keyboard::KeyCode;

    let mut assets = Assets::<Texture>::new();
    let white = white_texture(&mut assets);
    let mut text = TextRenderer::new(&minimal_valid_ttf()).unwrap();
    let mut draw_list = DrawList::new();
    let mut dir = DirectorController::new(&mut assets);
    dir.toggle_director();
    let mut world = World::new(2, 60, SimRole::Standalone);
    let ring = RewindRing::new();
    let viewport = Vec2::new(640.0, 360.0);
    let mut draw = |dir: &mut DirectorController, input: &UiInput| {
        draw_list.clear();
        dir.build_hud(
            &mut text,
            &mut draw_list,
            white,
            input,
            viewport,
            StatusBarFlags::default(),
            &mut world,
            &ring,
        );
        let _ = text.end_frame(&mut assets, &mut draw_list);
        draw_list.screen.len()
    };
    // Two annotations on the same region. A click on the visible marker
    // must open only its own detail view, without acting on that view.
    for id in ["older", "latest"] {
        dir.editor.annotations.push(DirectorAnnotation {
            id: id.to_owned(),
            author: "agent".to_owned(),
            kind: AnnotationKind::Rule,
            text: "Keep this aisle clear".to_owned(),
            zone: Some(SpatialZone {
                name: "@aisle".to_owned(),
                center_chunk: dir.flycam.chunk,
                center_local: dir.flycam.local_pos + Vec3::NEG_Z * 5.0,
                half_extents: Vec3::ONE,
                cylinder: false,
            }),
            ..DirectorAnnotation::default()
        });
    }
    let marker = viewport * 0.5 + Vec2::new(21.0, 0.0);
    draw(&mut dir, &UiInput::default());
    assert!(dir.pointer_over_controls(marker, viewport));
    draw(
        &mut dir,
        &UiInput {
            mouse_pos: marker,
            mouse_pressed: true,
            mouse_released: true,
            ..UiInput::default()
        },
    );
    draw(&mut dir, &UiInput::default());
    assert_eq!(dir.editor.open_id(), Some("latest"));
    assert!(dir.editor.command.is_none());
    dir.handle_winit_key(KeyCode::KeyH, true);
    assert_eq!(draw(&mut dir, &UiInput::default()), 0);
    assert!(!dir.pointer_over_controls(marker, viewport));
    dir.handle_winit_key(KeyCode::Escape, true);
    assert!(draw(&mut dir, &UiInput::default()) > 0);
    assert_eq!(dir.editor.open_id(), Some("latest"));
}

#[test]
fn saved_clip_review_cannot_start_live_play_or_change_an_existing_pause() {
    use winit::keyboard::KeyCode;
    let mut assets = Assets::<Texture>::new();
    let mut dir = DirectorController::new(&mut assets);
    dir.paused = true;
    dir.handle_winit_key(KeyCode::Tab, true);
    dir.review_tick = Some(350);
    dir.handle_winit_key(KeyCode::Space, true);
    dir.handle_winit_key(KeyCode::F2, true);
    assert!(dir.paused);
    assert!(!dir.tuner.open);
    assert_eq!(dir.sync_focus_state(1080, true).tick, 350);
    dir.handle_winit_key(KeyCode::Escape, true);
    assert_eq!(dir.sync_focus_state(1080, true).tick, 1080);
    dir.handle_winit_key(KeyCode::Space, true);
    assert!(!dir.paused);
    dir.handle_winit_key(KeyCode::Tab, true);
    assert!(dir.paused, "a pre-existing pause belongs to the host");
}

#[test]
fn timeline_does_not_retarget_an_in_progress_annotation() {
    let mut assets = Assets::<Texture>::new();
    let white = white_texture(&mut assets);
    let mut text = TextRenderer::new(&minimal_valid_ttf()).unwrap();
    let mut draw_list = DrawList::new();
    let mut dir = DirectorController::new(&mut assets);
    dir.toggle_director();
    let mut world = World::new(2, 60, SimRole::Standalone);
    let mut ring = RewindRing::new();
    for _ in 0..60 {
        ring.step_and_record(&mut world);
    }
    let viewport = Vec2::new(640.0, 360.0);
    let mut press_track = |dir: &mut DirectorController| {
        draw_list.clear();
        let press = UiInput {
            mouse_pos: Vec2::new(320., 335.),
            mouse_pressed: true,
            mouse_down: true,
            ..UiInput::default()
        };
        dir.build_hud(
            &mut text,
            &mut draw_list,
            white,
            &press,
            viewport,
            StatusBarFlags::default(),
            &mut world,
            &ring,
        );
        let _ = text.end_frame(&mut assets, &mut draw_list);
    };
    dir.editor.select_clip(
        mycelium_protocol::RewindClipBookmark {
            name: "@clip_1".into(),
            start_tick: 0,
            end_tick: 60,
        },
        viewport * 0.5,
    );
    dir.editor.draft.push_str("Inspect this turn");
    press_track(&mut dir);
    assert!(dir.rewind.scrubbed_tick.is_none());
    dir.editor.cancel();
    press_track(&mut dir);
    assert_eq!(dir.rewind.scrubbed_tick, Some(30));
}

#[test]
fn agent_activity_can_be_checked_without_replacing_a_draft() {
    use mycelium_protocol::{AgentConnection, AgentStatus, RewindClipBookmark};
    let mut assets = Assets::<Texture>::new();
    let white = white_texture(&mut assets);
    let mut text = TextRenderer::new(include_bytes!(
        "../../mycelium-render/assets/IBMPlexSans-Regular.ttf"
    ))
    .unwrap();
    let mut draw_list = DrawList::new();
    let mut dir = DirectorController::new(&mut assets);
    dir.toggle_director();
    let mut world = World::new(1, 60, SimRole::Standalone);
    let ring = RewindRing::new();
    let viewport = Vec2::new(640., 360.);
    dir.editor.select_clip(
        RewindClipBookmark {
            name: "@clip_1".into(),
            start_tick: 0,
            end_tick: 5,
        },
        viewport * 0.5,
    );
    dir.editor.insert_text("Look at the landing");
    dir.agent_status = AgentStatus {
        connection: AgentConnection::Busy,
        active: Some("Move the crate".into()),
        queued: 2,
    };
    let mut frame = |dir: &mut DirectorController, pressed| {
        draw_list.clear();
        dir.build_hud(
            &mut text,
            &mut draw_list,
            white,
            &UiInput {
                mouse_pos: Vec2::new(366., 24.),
                mouse_pressed: pressed,
                mouse_down: pressed,
                mouse_released: !pressed,
                ..Default::default()
            },
            viewport,
            StatusBarFlags::default(),
            &mut world,
            &ring,
        );
        let _ = text.end_frame(&mut assets, &mut draw_list);
    };
    frame(&mut dir, false);
    frame(&mut dir, true);
    frame(&mut dir, false);
    assert!(dir.editor.inbox_open && !dir.editor.captures_keyboard());
    // A disconnect must not turn the next click into a submit or lose the draft.
    dir.agent_status = AgentStatus::default();
    frame(&mut dir, false);
    frame(&mut dir, true);
    frame(&mut dir, false);
    assert!(dir.editor.captures_keyboard());
    assert_eq!(dir.editor.draft, "Look at the landing");
    assert!(dir.editor.command.is_none());
}
