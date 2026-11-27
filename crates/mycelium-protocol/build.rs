use std::path::{Path, PathBuf};
use std::process::Command;

fn git(manifest_dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(manifest_dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn resolve_git_path(manifest_dir: &Path, git_rel: &str) -> Option<PathBuf> {
    let raw = git(manifest_dir, &["rev-parse", "--git-path", git_rel])?;
    let path = PathBuf::from(&raw);
    Some(if path.is_absolute() {
        path
    } else {
        manifest_dir.join(path)
    })
}

fn watch_git_path(manifest_dir: &Path, git_rel: &str) -> bool {
    let Some(resolved) = resolve_git_path(manifest_dir, git_rel) else {
        return false;
    };
    if resolved.exists() {
        println!("cargo:rerun-if-changed={}", resolved.display());
        true
    } else {
        false
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let pkg_version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let manifest_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string()),
    );

    let version = if let Some(rev) = git(&manifest_dir, &["rev-parse", "--short=12", "HEAD"]) {
        watch_git_path(&manifest_dir, "HEAD");
        if let Some(head_ref) = git(&manifest_dir, &["symbolic-ref", "-q", "HEAD"])
            && !watch_git_path(&manifest_dir, &head_ref)
            && let Some(resolved) = resolve_git_path(&manifest_dir, &head_ref)
        {
            // Packed-refs case: the loose ref file does not exist yet. Watch the
            // nearest existing parent directory (e.g. `refs/heads`) alongside
            // `packed-refs` so the first commit creating the loose ref retriggers.
            let mut ancestor = resolved.parent();
            while let Some(dir) = ancestor {
                if dir.exists() {
                    println!("cargo:rerun-if-changed={}", dir.display());
                    break;
                }
                ancestor = dir.parent();
            }
        }
        watch_git_path(&manifest_dir, "packed-refs");
        format!("{pkg_version}+{rev}")
    } else {
        pkg_version
    };

    println!("cargo:rustc-env=MYCELIUM_ENGINE_VERSION={version}");
}
