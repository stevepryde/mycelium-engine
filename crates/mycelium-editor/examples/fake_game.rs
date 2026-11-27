//! A stand-in game loop for exercising the dev host: answers `describe_game`, `screenshot`
//! and `scene_info` (with every changed file it has been told of), leaves every other tool
//! unhandled, and logs `files_changed` notices.

use std::time::Duration;

use mycelium_editor::{Content, ENV_DATA_DIR, EditorLink, Event, LogLevel, ToolOutcome};

/// A 1x1 PNG.
const PIXEL_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGMwWBAAAAIkASGONH4iAAAAAElFTkSuQmCC";

fn main() {
    println!("fake game started");
    if let Ok(data_dir) = std::env::var(ENV_DATA_DIR) {
        println!("data_dir: {data_dir}");
    }
    let Some(link) = EditorLink::connect("standalone", "fake game") else {
        println!("no dev host; exiting");
        return;
    };
    let mut changed: Vec<String> = Vec::new();
    loop {
        // Tick boundary.
        for event in link.poll() {
            match event {
                Event::Request(request) => match request.tool.as_str() {
                    "describe_game" => request.respond(ToolOutcome::Ok {
                        content: vec![Content::Text {
                            text: "fake game: no components".into(),
                        }],
                    }),
                    "screenshot" => request.respond(ToolOutcome::Ok {
                        content: vec![Content::Image {
                            data: PIXEL_PNG.into(),
                            mime_type: "image/png".into(),
                        }],
                    }),
                    "scene_info" => request.respond(ToolOutcome::Ok {
                        content: vec![Content::Text {
                            text: format!("changed so far: {}", changed.join(", ")),
                        }],
                    }),
                    _ => {} // Dropped: answers "not implemented".
                },
                Event::FilesChanged(paths) => {
                    changed.extend(paths.iter().cloned());
                    link.log(
                        LogLevel::Info,
                        format!("files_changed: {}", paths.join(", ")),
                    );
                }
                Event::Shutdown => {
                    println!("fake game shutting down");
                    return;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(16));
    }
}
