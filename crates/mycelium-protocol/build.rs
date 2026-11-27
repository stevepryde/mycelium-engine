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

fn watch_git_path(manifest_dir: &Path, git_rel: &str) {
    let Some(raw) = git(manifest_dir, &["rev-parse", "--git-path", git_rel]) else {
        return;
    };
    let path = PathBuf::from(&raw);
    let resolved = if path.is_absolute() {
        path
    } else {
        manifest_dir.join(path)
    };
    if resolved.exists() {
        println!("cargo:rerun-if-changed={}", resolved.display());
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
        if let Some(head_ref) = git(&manifest_dir, &["symbolic-ref", "-q", "HEAD"]) {
            watch_git_path(&manifest_dir, &head_ref);
        }
        watch_git_path(&manifest_dir, "packed-refs");
        format!("{pkg_version}+{rev}")
    } else {
        pkg_version
    };

    println!("cargo:rustc-env=MYCELIUM_ENGINE_VERSION={version}");
}
