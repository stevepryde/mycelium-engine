use std::process::Command;

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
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
}
