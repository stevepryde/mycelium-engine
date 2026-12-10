//! End-to-end 4-target standalone release export verification (`PROJ-1`, `PROJ-2`, `PROJ-6`..`PROJ-8`).

use std::path::Path;
use std::process::Command;

use mycelium_dev::{
    BUNDLE_FILENAME, BundleReader, ExportTarget, NOTICES_FILENAME, WEB_HEADERS_FILENAME,
    export_target, load_engine_config,
};

#[test]
#[ignore = "long: compiles full release native, macos-app, web wasm32 LTO, and server binaries"]
fn full_four_target_exports_build_verify_codesign_and_run_standalone() {
    let engine_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("engine workspace root");
    let myce_exe = env!("CARGO_BIN_EXE_myce");

    let tmp = tempfile::tempdir().unwrap();
    let game_dir = tmp.path().join("starlight-arena");

    // 1. Scaffold clean game workspace pointing at our local engine checkout (`myce new`)
    let status = Command::new(myce_exe)
        .args([
            "new",
            game_dir.to_str().unwrap(),
            "--engine",
            engine_root.to_str().unwrap(),
            "--port",
            "7899",
        ])
        .status()
        .expect("run myce new");
    assert!(status.success(), "myce new failed");

    // Add a valid 4x4 RGBA PNG asset + `assets/LICENSES.ron` + valid `.wgsl` HDR effect shader
    let mut png_bytes = Vec::new();
    {
        use image::ImageEncoder;
        let rgba = [180u8, 200, 240, 255].repeat(16);
        image::codecs::png::PngEncoder::new(&mut png_bytes)
            .write_image(&rgba, 4, 4, image::ExtendedColorType::Rgba8)
            .unwrap();
    }
    std::fs::write(game_dir.join("assets/albedo.png"), &png_bytes).unwrap();
    std::fs::write(
        game_dir.join("assets/LICENSES.ron"),
        "[\n    (asset: \"assets/albedo.png\", license: \"CC0-1.0\", author: \"Mycelium QA\"),\n]\n",
    )
    .unwrap();
    std::fs::write(
        game_dir.join("shaders/tint.wgsl"),
        r#"struct EffectParams {
    strength: f32,
};

fn hdr_effect(uv: vec2<f32>, color: vec3<f32>, depth: f32, params: EffectParams) -> vec3<f32> {
    return color * (1.0 + params.strength * 0.0 * (uv.x + depth));
}
"#,
    )
    .unwrap();

    let cfg = load_engine_config(&game_dir).expect("load engine.ron");

    // 2. Export `native` and run `--smoke` from an empty isolated directory (no source repo!)
    let native_rep = export_target(&game_dir, &cfg, ExportTarget::Native).expect("export native");
    assert!(native_rep.dir.join(BUNDLE_FILENAME).is_file());
    assert!(native_rep.dir.join(NOTICES_FILENAME).is_file());
    let native_bundle_bytes = std::fs::read(native_rep.dir.join(BUNDLE_FILENAME)).unwrap();
    let native_bundle = BundleReader::from_slice(&native_bundle_bytes).unwrap();
    native_bundle.verify_hashes().unwrap();
    assert!(native_bundle.get("engine.ron").is_some());
    assert!(native_bundle.get("assets/albedo.ktx2").is_some());
    assert!(native_bundle.get("shaders/tint.wgsl").is_some());

    let run_native_dir = tmp.path().join("isolated-native-run");
    std::fs::create_dir_all(&run_native_dir).unwrap();
    std::fs::copy(native_rep.dir.join("client"), run_native_dir.join("client")).unwrap();
    std::fs::copy(
        native_rep.dir.join(BUNDLE_FILENAME),
        run_native_dir.join(BUNDLE_FILENAME),
    )
    .unwrap();
    let native_run = Command::new(run_native_dir.join("client"))
        .current_dir(&run_native_dir)
        .arg("--smoke")
        .status()
        .expect("run isolated native client");
    assert!(
        native_run.success(),
        "isolated native export --smoke failed"
    );

    // 3. Export `macos-app`, verify `codesign --verify --deep --strict`, and run `--smoke` from `/tmp`!
    let mac_rep = export_target(&game_dir, &cfg, ExportTarget::MacosApp).expect("export macos-app");
    let app_dir = mac_rep.dir.join("Starlight Arena.app");
    assert!(app_dir.join("Contents/Info.plist").is_file());
    assert!(app_dir.join("Contents/MacOS/client").is_file());
    assert!(app_dir.join("Contents/Resources/game.bundle").is_file());
    assert!(
        app_dir
            .join("Contents/Resources/THIRD_PARTY_NOTICES.txt")
            .is_file()
    );
    if Path::new("/usr/bin/codesign").is_file() {
        let cs = Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&app_dir)
            .status()
            .expect("run codesign --verify");
        assert!(cs.success(), "codesign --verify --deep --strict failed");
    }
    let empty_cwd = tmp.path().join("empty-cwd");
    std::fs::create_dir_all(&empty_cwd).unwrap();
    let mac_run = Command::new(app_dir.join("Contents/MacOS/client"))
        .current_dir(&empty_cwd)
        .arg("--smoke")
        .status()
        .expect("run macos-app binary");
    assert!(mac_run.success(), "macos-app binary --smoke failed");

    // 4. Export `web` (`wasm32-unknown-unknown` `[profile.web]` + `wasm-bindgen --target web`)
    let web_rep = export_target(&game_dir, &cfg, ExportTarget::Web).expect("export web");
    assert!(web_rep.dir.join("index.html").is_file());
    assert!(web_rep.dir.join(WEB_HEADERS_FILENAME).is_file());
    assert!(web_rep.dir.join("game.js").is_file());
    assert!(web_rep.dir.join("game_bg.wasm").is_file());
    assert!(web_rep.dir.join(BUNDLE_FILENAME).is_file());
    assert!(web_rep.dir.join(NOTICES_FILENAME).is_file());
    let wasm_bytes = std::fs::read(web_rep.dir.join("game_bg.wasm")).unwrap();
    assert_eq!(&wasm_bytes[0..4], b"\0asm");
    let wasm_lossy = String::from_utf8_lossy(&wasm_bytes);
    assert!(
        !wasm_lossy.contains("DirectorController"),
        "release web export must strip dev DirectorController symbols (ARCH-7)"
    );
    assert!(
        !wasm_lossy.contains("/mcp"),
        "release web export must strip dev MCP symbols (ARCH-7)"
    );
    let html = std::fs::read_to_string(web_rep.dir.join("index.html")).unwrap();
    assert!(html.contains("__MYCELIUM_BUNDLE_PROMISE"));
    assert!(html.contains("__MYCELIUM_CONNECT"));
    assert!(html.contains("mycelium-boot-overlay"));
    assert!(!html.contains("\"/game."));

    // 5. Export `server` and verify server-subset `game.bundle` + headless execution from empty folder!
    let srv_rep = export_target(&game_dir, &cfg, ExportTarget::Server).expect("export server");
    let srv_bundle_bytes = std::fs::read(srv_rep.dir.join(BUNDLE_FILENAME)).unwrap();
    let srv_bundle = BundleReader::from_slice(&srv_bundle_bytes).unwrap();
    srv_bundle.verify_hashes().unwrap();
    assert!(srv_bundle.get("engine.ron").is_some());
    assert!(srv_bundle.get("assets/albedo.ktx2").is_none());
    assert!(srv_bundle.get("shaders/tint.wgsl").is_none());
    let srv_notices = std::fs::read_to_string(srv_rep.dir.join(NOTICES_FILENAME)).unwrap();
    assert!(srv_notices.contains("CC0-1.0"));
    assert!(!srv_notices.contains("\n- winit "));

    let run_srv_dir = tmp.path().join("isolated-server-run");
    std::fs::create_dir_all(&run_srv_dir).unwrap();
    std::fs::copy(srv_rep.dir.join("server"), run_srv_dir.join("server")).unwrap();
    std::fs::copy(
        srv_rep.dir.join(BUNDLE_FILENAME),
        run_srv_dir.join(BUNDLE_FILENAME),
    )
    .unwrap();
    let srv_run = Command::new(run_srv_dir.join("server"))
        .current_dir(&run_srv_dir)
        .args(["--ticks", "5"])
        .status()
        .expect("run isolated headless server");
    assert!(
        srv_run.success(),
        "isolated headless server --ticks 5 failed"
    );
}

#[test]
#[ignore = "long: builds wasm32 web export and drives Chromium WebGPU"]
fn headless_chromium_webgpu_boots_exported_web_build_and_connects_server() {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    let chrome = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "chromium",
        "google-chrome",
    ]
    .into_iter()
    .find(|cand| {
        Path::new(cand).is_file()
            || Command::new("which")
                .arg(cand)
                .output()
                .is_ok_and(|o| o.status.success())
    })
    .expect("Chrome/Chromium binary required for headless WebGPU E2E test");

    let engine_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("engine workspace root");
    let myce_exe = env!("CARGO_BIN_EXE_myce");
    let tmp = tempfile::tempdir().unwrap();
    let game_dir = tmp.path().join("webgpu-e2e");

    let status = Command::new(myce_exe)
        .args([
            "new",
            game_dir.to_str().unwrap(),
            "--engine",
            engine_root.to_str().unwrap(),
            "--port",
            "7901",
        ])
        .status()
        .expect("run myce new");
    assert!(status.success(), "myce new failed");

    let cfg = load_engine_config(&game_dir).expect("load engine.ron");
    let web_rep = export_target(&game_dir, &cfg, ExportTarget::Web).expect("export web");
    let srv_rep = export_target(&game_dir, &cfg, ExportTarget::Server).expect("export server");

    // Pick ephemeral ports for static HTTP server and game server (UDP + WS).
    let http_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let http_port = http_listener.local_addr().unwrap().port();
    http_listener.set_nonblocking(true).unwrap();

    let srv_port_probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let udp_port = srv_port_probe.local_addr().unwrap().port();
    drop(srv_port_probe);
    let ws_port = udp_port.saturating_add(1);

    let mut srv_child = Command::new(srv_rep.dir.join("server"))
        .current_dir(&srv_rep.dir)
        .args(["--port", &udp_port.to_string()])
        .spawn()
        .expect("spawn exported server");

    let web_dir = web_rep.dir.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let http_thread = std::thread::spawn(move || {
        while !stop_srv.load(Ordering::Relaxed) {
            match http_listener.accept() {
                Ok((mut stream, _)) => {
                    let mut req_buf = [0u8; 2048];
                    let n = stream.read(&mut req_buf).unwrap_or(0);
                    let req_line = std::str::from_utf8(&req_buf[..n])
                        .unwrap_or("")
                        .lines()
                        .next()
                        .unwrap_or("");
                    let raw_path = req_line.split_whitespace().nth(1).unwrap_or("/");
                    let clean_path = raw_path.split('?').next().unwrap_or("/");
                    let rel = if clean_path == "/" {
                        "index.html"
                    } else {
                        clean_path.trim_start_matches('/')
                    };
                    let mime = match rel.rsplit_once('.').map(|(_, ext)| ext) {
                        Some("html") => "text/html; charset=utf-8",
                        Some("js" | "mjs") => "text/javascript; charset=utf-8",
                        Some("wasm") => "application/wasm",
                        Some("bundle") => "application/octet-stream",
                        _ => "application/octet-stream",
                    };
                    let full = web_dir.join(rel);
                    if let Ok(body) = std::fs::read(&full) {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Embedder-Policy: credentialless\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        let _ = stream.write_all(&body);
                    } else {
                        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let url = format!("http://127.0.0.1:{http_port}/index.html?connect=127.0.0.1:{ws_port}");
    let out = Command::new(chrome)
        .args([
            "--headless=new",
            "--enable-unsafe-webgpu",
            "--use-angle=metal",
            "--dump-dom",
            "--virtual-time-budget=5000",
            &url,
        ])
        .output()
        .expect("run headless Chromium");

    stop.store(true, Ordering::Relaxed);
    let _ = http_thread.join();
    let _ = srv_child.kill();
    let _ = srv_child.wait();

    assert!(
        out.status.success(),
        "Chromium exited non-zero: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let dom = String::from_utf8_lossy(&out.stdout);
    assert!(
        dom.contains("id=\"mycelium-canvas\""),
        "DOM missing #mycelium-canvas"
    );
    assert!(
        !dom.contains("class=\"error\"") && !dom.contains("role=\"alert\""),
        "browser reported boot error in DOM: {dom}"
    );
    assert!(
        dom.contains("display: none") || dom.contains("hidden=\"\""),
        "expected #mycelium-boot-overlay to hide after first WebGPU frame: {dom}"
    );
}
