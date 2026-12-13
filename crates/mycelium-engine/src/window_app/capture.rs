//! Freeze the selected context on save. Merely picking a target never creates an
//! artifact, and a missing attachment must not discard the text or spatial data.

use crate::EngineRuntime;
use mycelium_director::{DeixisState, DirectorController};
use mycelium_protocol::DirectorAnnotation;
use mycelium_render::RenderBridge;

#[cfg(not(target_arch = "wasm32"))]
const ARTIFACT_DIR: &str = ".mycelium/annotations";

pub(super) fn capture(
    runtime: &mut EngineRuntime,
    bridge: &mut RenderBridge,
    dir: &DirectorController,
    note: &mut DirectorAnnotation,
) -> Result<(), String> {
    note.tick = runtime.viewed_world().tick();
    note.camera_chunk = dir.flycam.chunk;
    note.camera_local = dir.flycam.local_pos;
    note.camera_forward = dir.flycam.forward();
    note.fov_y_degrees = dir.flycam.fov_y_degrees;
    if note.zone.is_none() {
        note.zone.clone_from(&dir.editor.zone);
    }
    if let Some(zone) = &mut note.zone {
        let mut index = 1;
        zone.name = loop {
            let name = format!("@zone_{index}");
            if !dir.deixis.zones.iter().any(|other| other.name == name) {
                break name;
            }
            index += 1;
        };
    }

    let mut selection = DeixisState::default();
    let mut index = 1;
    for hit in &dir.editor.selected {
        let mut pin = selection.place_pin(
            hit,
            runtime.viewed_manager(),
            &|lineage| runtime.resolve_viewed_lineage_info(lineage),
            None,
        );
        pin.name = loop {
            let name = format!("@{index}");
            index += 1;
            if !dir.deixis.pins.iter().any(|other| other.name == name) {
                break name;
            }
        };
        runtime.enrich_spatial_pin(&mut pin, dir.chunk_size);
        note.pins.push(pin);
    }

    #[cfg(any(not(feature = "render-3d"), target_arch = "wasm32"))]
    let _ = bridge;
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !cfg!(feature = "render-3d") && note.clip.is_none() {
            return Ok(());
        }
        let directory = create_directory(&runtime.project_root)?;
        let mut warnings = Vec::new();
        if let Some(clip) = &note.clip {
            let path = format!("{directory}/clip.tape.ron");
            match runtime.save_clip_tape(clip, &path) {
                Ok(_) => note.tape_path = Some(path),
                Err(err) => warnings.push(format!("Clip unavailable: {err}")),
            }
        }
        #[cfg(feature = "render-3d")]
        {
            // An annotation isn't an agent observation. Preserve both the PiP
            // frame and the comparison baseline used by observe_view.
            let result = bridge
                .with_annotation_view(|bridge| capture_images(runtime, bridge, note, &directory));
            if let Err(err) = result {
                warnings.push(format!("Image unavailable: {err}"));
            }
        }
        if !warnings.is_empty() {
            return Err(warnings.join("\n"));
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn create_directory(root: &std::path::Path) -> Result<String, String> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|err| err.to_string())?
        .as_nanos();
    let directory = format!("{ARTIFACT_DIR}/{stamp:x}-{}", std::process::id());
    // User projects may include symlinks. Don't follow one outside the
    // workspace while creating the capture directory or restoring a view.
    let mut base = root.to_owned();
    for part in std::path::Path::new(ARTIFACT_DIR).iter() {
        base.push(part);
        match std::fs::create_dir(&base) {
            Ok(()) => {}
            Err(err)
                if err.kind() == std::io::ErrorKind::AlreadyExists
                    && base.symlink_metadata().is_ok_and(|m| m.is_dir()) => {}
            Err(err) => return Err(format!("Creating {}: {err}", base.display())),
        }
    }
    // Exclusive creation prevents a pre-existing file from being overwritten.
    std::fs::create_dir(root.join(&directory)).map_err(|err| err.to_string())?;
    Ok(directory)
}

#[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
fn capture_images(
    runtime: &EngineRuntime,
    bridge: &mut RenderBridge,
    note: &mut DirectorAnnotation,
    directory: &str,
) -> Result<(), String> {
    use mycelium_api::WorldPos3d;
    use mycelium_render::{AgentCameraPose, ObserveChannel, ObservePreset};

    let viewport = bridge.surface_logical_viewport().0;
    let size = (viewport * (1280.0 / viewport.max_element().max(1.0)).min(1.0))
        .round()
        .max(glam::Vec2::ONE)
        .as_uvec2();
    let mut save = |pose: AgentCameraPose, w, h, file: &str| -> Result<String, String> {
        let output = bridge.observe_view(
            runtime.viewed_world(),
            Some(runtime.viewed_manager()),
            &pose,
            ObservePreset::Single,
            w,
            h,
            &[ObserveChannel::Rgb],
            &[],
        )?;
        let png = output.channels.get("rgb").ok_or("Missing RGB capture")?;
        let path = format!("{directory}/{file}");
        std::fs::write(runtime.project_root.join(&path), png).map_err(|err| err.to_string())?;
        Ok(path)
    };
    let cs = runtime.viewed_manager().chunk_size;
    let eye = WorldPos3d::new(note.camera_chunk, note.camera_local);
    let pose = AgentCameraPose {
        eye,
        look_at: eye.add_offset(note.camera_forward * 10.0, cs),
        fov_y_degrees: note.fov_y_degrees,
        ..AgentCameraPose::default()
    };
    note.screenshot_path = Some(save(pose, size.x, size.y, "view.png")?);
    for (index, pin) in note.pins.iter_mut().enumerate() {
        let target = WorldPos3d::new(pin.chunk, pin.local_pos);
        // Keep the close-up on the unobstructed segment from the original eye
        // to the selected surface, even beside a wall in a narrow room.
        let offset = target.delta_to(eye, cs).clamp_length_max(3.0);
        let close_up = AgentCameraPose {
            eye: target.add_offset(offset, cs),
            look_at: target,
            fov_y_degrees: 50.0,
            ..AgentCameraPose::default()
        };
        pin.thumbnail_path = Some(save(close_up, 384, 384, &format!("pin_{index}.png"))?);
    }
    Ok(())
}

pub(super) fn compare(
    runtime: &EngineRuntime,
    bridge: &mut RenderBridge,
    dir: &mut DirectorController,
    note: &DirectorAnnotation,
) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (runtime, bridge, dir, note);
        Err("Saved images are available in the desktop dev host".into())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        use mycelium_director::sgl_2d::assets::Texture;

        let rel = note.screenshot_path.as_deref().ok_or("No saved view")?;
        let root = runtime
            .project_root
            .canonicalize()
            .map_err(|err| err.to_string())?;
        let path = root
            .join(rel)
            .canonicalize()
            .map_err(|_| "Saved view unavailable")?;
        if !path.starts_with(root.join(ARTIFACT_DIR))
            || !path.ends_with("view.png")
            || !path.is_file()
        {
            return Err("Invalid saved view".into());
        }
        let image = Texture::load(&path).map_err(|err| err.to_string())?;
        dir.editor.comparison_size = glam::Vec2::new(image.width as f32, image.height as f32);
        // Assets::insert replaces by path, retaining the handle across comparisons.
        let handle = bridge
            .assets_2d
            .insert("mycelium://director/before".into(), image);
        bridge.hud_2d.upload_handle(
            handle,
            &bridge.assets_2d,
            &bridge.device.device,
            &bridge.device.queue,
        );
        dir.editor.comparison = Some(handle);
        Ok(())
    }
}
