use std::path::{Path, PathBuf};
use std::process::Command;

fn fnv1a_64_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    fnv1a_64_update(0xcbf2_9ce4_8422_2325, bytes)
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn compute_engine_api_hash(manifest_dir: &Path) -> [u8; 32] {
    let src_dir = manifest_dir.join("src");
    println!("cargo:rerun-if-changed={}", src_dir.display());
    let mut files = Vec::new();
    collect_rs_files(&src_dir, &mut files);
    files.sort();

    // Four independent salted FNV-1a 64-bit lanes over CARGO_PKG_VERSION + sorted src/*.rs bytes.
    let pkg_ver = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let mut lanes: [u64; 4] = [
        0xcbf2_9ce4_8422_2325,
        0xaf63_dc4c_8601_ec8c,
        0x8422_2325_cbf2_9ce4,
        0x1000_0000_01b3_55aa,
    ];
    for (idx, lane) in lanes.iter_mut().enumerate() {
        *lane = fnv1a_64_update(*lane, &[idx as u8]);
        *lane = fnv1a_64_update(*lane, pkg_ver.as_bytes());
    }
    for path in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        let rel = path
            .strip_prefix(manifest_dir)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let bytes = std::fs::read(path).unwrap_or_default();
        for lane in &mut lanes {
            *lane = fnv1a_64_update(*lane, rel.as_bytes());
            *lane = fnv1a_64_update(*lane, &[0]);
            *lane = fnv1a_64_update(*lane, &bytes);
            *lane = fnv1a_64_update(*lane, &[0xff]);
        }
    }
    let mut out = [0u8; 32];
    for (i, lane) in lanes.into_iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&lane.to_le_bytes());
    }
    out
}

fn main() {
    println!("cargo:rerun-if-env-changed=RUSTC");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let version_out = Command::new(&rustc)
        .arg("--version")
        .arg("--verbose")
        .output()
        .map(|o| o.stdout)
        .unwrap_or_else(|_| b"unknown-rustc".to_vec());
    let hash = fnv1a_64(&version_out);
    println!("cargo:rustc-env=MYCELIUM_RUSTC_VERSION_HASH={hash}");

    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string()));
    let api_hash = compute_engine_api_hash(&manifest_dir);
    let mut hex = String::with_capacity(64);
    for b in api_hash {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    println!("cargo:rustc-env=MYCELIUM_ENGINE_API_HASH={hex}");
}
