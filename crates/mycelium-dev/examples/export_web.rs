//! Export a game for the browser, for the browser tests (`browser/`):
//!
//! ```text
//! export_web <project> <package> <out_dir>
//! ```
//!
//! Packs `<project>/game` and calls `export_web`. Build it inside the game's
//! own workspace (`cargo build -p mycelium-dev --example export_web` there),
//! as that game's dev host is built, so it shares the game's `Cargo.lock`.

use std::path::Path;

use mycelium_core::{DiskSource, pack_bundle};
use mycelium_dev::web_export::export_web;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [project, package, out_dir] = args.as_slice() else {
        eprintln!("usage: export_web <project> <package> <out_dir>");
        std::process::exit(2);
    };
    let project = Path::new(project);
    let exported = pack_bundle(&DiskSource::new(project.join("game")))
        .and_then(|bundle| export_web(project, package, &bundle, Path::new(out_dir)));
    match exported {
        Ok(files) => {
            for file in files {
                println!("{}", file.display());
            }
        }
        Err(problem) => {
            eprintln!("{problem}");
            std::process::exit(1);
        }
    }
}
