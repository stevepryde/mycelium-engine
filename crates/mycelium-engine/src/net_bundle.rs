//! Standalone `game.bundle` auto-discovery (`PROJ-6`, `PROJ-7`) and `NetServer` / `NetClient`
//! multiplayer session wiring (`NET-1`..`NET-10`).

use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;

use mycelium_api::WorldTransform3d;
use mycelium_schema::ChunkCoord;
use mycelium_sim::sgl_net::{ClientIo, ServerIo};
use mycelium_sim::{NetClient, NetClientConfig, NetServer, NetServerConfig};
#[cfg(not(target_arch = "wasm32"))]
use mycelium_world::BUNDLE_FILENAME;
use mycelium_world::{BundleReader, WorldManager};

use crate::runtime::{EngineRuntime, RuntimeManifest};

/// Parsed browser query parameters from `window.location.search` (`PROJ-7`, `NET-2`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserQueryParams {
    pub connect: Option<String>,
    pub player_name: Option<String>,
    pub compile_jobs: Option<usize>,
    pub has_dev_control: bool,
}

/// Percent-decode a single URL query component (`%XX` UTF-8 bytes and `+` -> `' '`).
#[must_use]
pub fn percent_decode_query_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parse and percent-decode `?connect=...`, `?name=...`, `?compile_jobs=...`, and `?control=...`.
#[must_use]
pub fn parse_browser_query_params(search: &str) -> BrowserQueryParams {
    let mut out = BrowserQueryParams::default();
    let trimmed = search.trim_start_matches('?');
    let trimmed = trimmed.split('#').next().unwrap_or(trimmed);
    for pair in trimmed.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((raw_k, raw_v)) = pair.split_once('=') else {
            continue;
        };
        let key = percent_decode_query_component(raw_k);
        let val = percent_decode_query_component(raw_v);
        let val_trimmed = val.trim();
        match key.as_str() {
            "connect" if !val_trimmed.is_empty() => {
                out.connect = Some(val_trimmed.to_string());
            }
            "name" if !val_trimmed.is_empty() => {
                out.player_name = Some(val_trimmed.to_string());
            }
            "compile_jobs" if !val_trimmed.is_empty() => {
                out.compile_jobs = val_trimmed.parse::<usize>().ok();
            }
            "control" if !val_trimmed.is_empty() => {
                out.has_dev_control = true;
            }
            _ => {}
        }
    }
    out
}

/// Normalize a user-supplied WebSocket endpoint (`127.0.0.1:8802`, `ws://127.0.0.1:8802`,
/// `ws://127.0.0.1:8802/`, `wss://play.example.com/custom/ws`) into a valid WebSocket URL.
///
/// Rules (`NET-2`):
/// 1. Trim whitespace; choose default scheme `"wss"` if `page_is_https` else `"ws"` when
///    `ws://` / `wss://` is omitted.
/// 2. Split optional `?query` / `#fragment`.
/// 3. Inspect the authority + path portion after `scheme://`:
///    - If path is empty or `"/"`, append `"/game/ws"` (`sgl_net::websocket::GAME_PATH`).
///    - If an explicit non-root path is provided (e.g. `"/game/ws"` or `"/proxy/ws"`), preserve it verbatim.
/// 4. Re-attach any `?query`.
#[must_use]
pub fn normalize_ws_url_for_protocol(raw: &str, page_is_https: bool) -> String {
    let trimmed = raw.trim();
    let (scheme, rest) = if let Some(after) = trimmed.strip_prefix("ws://") {
        ("ws", after)
    } else if let Some(after) = trimmed.strip_prefix("wss://") {
        ("wss", after)
    } else {
        (if page_is_https { "wss" } else { "ws" }, trimmed)
    };
    let (before_frag, _) = rest.split_once('#').unwrap_or((rest, ""));
    let (authority_and_path, query) = match before_frag.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (before_frag, None),
    };
    let (authority, path) = match authority_and_path.find('/') {
        None => (authority_and_path, "/game/ws"),
        Some(idx) => {
            let auth = &authority_and_path[..idx];
            let p = &authority_and_path[idx..];
            if p.is_empty() || p == "/" {
                (auth, "/game/ws")
            } else {
                (auth, p)
            }
        }
    };
    match query {
        Some(q) => format!("{scheme}://{authority}{path}?{q}"),
        None => format!("{scheme}://{authority}{path}"),
    }
}

/// Returns `true` on `wasm32` when `?connect=<non-empty>` or `globalThis.__MYCELIUM_CONNECT` is set.
#[cfg(target_arch = "wasm32")]
#[must_use]
pub fn browser_url_has_connect() -> bool {
    if let Some(win) = web_sys::window()
        && let Ok(search) = win.location().search()
        && parse_browser_query_params(&search).connect.is_some()
    {
        return true;
    }
    js_sys::Reflect::get(&js_sys::global(), &"__MYCELIUM_CONNECT".into())
        .ok()
        .and_then(|v| v.as_string())
        .is_some_and(|s| !s.trim().is_empty())
}

/// Load `RuntimeManifest` from virtual files first, then `"engine.ron"` packed inside `bundle`,
/// falling back to `RuntimeManifest::default()` with zero archive copies.
pub fn load_manifest_from_bundle_or_virtual(
    bundle: Option<&BundleReader>,
    virtual_files: &BTreeMap<String, Arc<[u8]>>,
) -> Result<RuntimeManifest, String> {
    if let Some(bytes) = virtual_files.get("engine.ron") {
        let text = std::str::from_utf8(bytes)
            .map_err(|e| format!("virtual engine.ron is not valid UTF-8: {e}"))?;
        return RuntimeManifest::from_ron_str(text).map_err(|e| format!("virtual {e}"));
    }
    if let Some(reader) = bundle
        && let Some(text) = reader.get_str("engine.ron")?
    {
        return RuntimeManifest::from_ron_str(text).map_err(|e| format!("bundled {e}"));
    }
    Ok(RuntimeManifest::default())
}

/// Discover `game.bundle` bytes from the working directory, adjacent to the executable
/// (`export/native` & `export/server`), inside macOS `.app/Contents/Resources/game.bundle`,
/// or from browser `globalThis.__MYCELIUM_BUNDLE_BYTES` (`export/web`) (`PROJ-6`, `PROJ-7`).
#[must_use]
pub fn discover_bundle_bytes(project_root: &Path) -> Option<Vec<u8>> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let direct = project_root.join(BUNDLE_FILENAME);
        if direct.is_file()
            && let Ok(bytes) = std::fs::read(&direct)
        {
            return Some(bytes);
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(exe_dir) = exe.parent()
        {
            let beside_exe = exe_dir.join(BUNDLE_FILENAME);
            if beside_exe.is_file()
                && let Ok(bytes) = std::fs::read(&beside_exe)
            {
                return Some(bytes);
            }
            let macos_res = exe_dir.join("../Resources").join(BUNDLE_FILENAME);
            if macos_res.is_file()
                && let Ok(bytes) = std::fs::read(&macos_res)
            {
                return Some(bytes);
            }
        }
        None
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = project_root;
        use wasm_bindgen::JsCast;
        let global = js_sys::global();
        let val = js_sys::Reflect::get(&global, &"__MYCELIUM_BUNDLE_BYTES".into()).ok()?;
        let arr = val.dyn_into::<js_sys::Uint8Array>().ok()?;
        (arr.length() > 0).then(|| arr.to_vec())
    }
}

/// Load `RuntimeManifest` from `project_root/engine.ron` if present, falling back to `"engine.ron"`
/// packed inside an already-parsed `BundleReader`, or `RuntimeManifest::default()`.
pub fn load_manifest_from_disk_or_bundle_reader(
    project_root: &Path,
    bundle: Option<&BundleReader>,
) -> Result<RuntimeManifest, String> {
    let disk_path = project_root.join("engine.ron");
    if disk_path.is_file() {
        return RuntimeManifest::load_or_default(project_root);
    }
    if let Some(reader) = bundle
        && let Some(text) = reader.get_str("engine.ron")?
    {
        return RuntimeManifest::from_ron_str(text).map_err(|e| format!("bundled {e}"));
    }
    Ok(RuntimeManifest::default())
}

/// Load `RuntimeManifest` from `project_root/engine.ron` if present, falling back to `"engine.ron"`
/// packed inside `bundle_bytes`, or `RuntimeManifest::default()`.
pub fn load_manifest_from_disk_or_bundle(
    project_root: &Path,
    bundle_bytes: Option<&[u8]>,
) -> Result<RuntimeManifest, String> {
    let disk_path = project_root.join("engine.ron");
    if disk_path.is_file() {
        return RuntimeManifest::load_or_default(project_root);
    }
    if let Some(bytes) = bundle_bytes {
        let reader = BundleReader::from_slice(bytes)?;
        if let Some(text) = reader.get_str("engine.ron")? {
            return RuntimeManifest::from_ron_str(text).map_err(|e| format!("bundled {e}"));
        }
    }
    Ok(RuntimeManifest::default())
}

/// Load initial `world/prefabs/*.prefab.ron` and `world/regions/*.region.ron` from loose disk
/// directories (when present) or from `game.bundle`, returning `(loaded_any, content_manifest_hash)`.
pub fn load_world_content_and_hash(
    project_root: &Path,
    bundle_bytes: Option<&[u8]>,
    world_manager: &mut WorldManager,
) -> Result<(bool, [u8; 32]), String> {
    let reader = bundle_bytes
        .map(|bytes| {
            let r = BundleReader::from_slice(bytes)?;
            r.verify_hashes()?;
            Ok::<_, String>(r)
        })
        .transpose()?;
    load_world_content_and_hash_with_virtual(
        project_root,
        reader.as_ref(),
        &BTreeMap::new(),
        world_manager,
    )
}

/// Load initial `world/prefabs/*.prefab.ron` and `world/regions/*.region.ron` from loose disk,
/// virtual dev-host overrides, or a pre-verified `BundleReader`, returning
/// `(loaded_any, content_manifest_hash)` without copying the archive buffer.
pub fn load_world_content_and_hash_with_virtual(
    project_root: &Path,
    bundle: Option<&BundleReader>,
    virtual_files: &BTreeMap<String, Arc<[u8]>>,
    world_manager: &mut WorldManager,
) -> Result<(bool, [u8; 32]), String> {
    let mut prefabs: BTreeMap<String, String> = BTreeMap::new();
    let mut regions: BTreeMap<String, String> = BTreeMap::new();

    collect_loose_ron(
        project_root,
        &project_root.join("world/prefabs"),
        ".prefab.ron",
        &mut prefabs,
    )?;
    collect_loose_ron(
        project_root,
        &project_root.join("world/regions"),
        ".region.ron",
        &mut regions,
    )?;

    if !virtual_files.is_empty() {
        for (path, bytes) in virtual_files {
            if path.starts_with("world/prefabs/") && path.ends_with(".prefab.ron") {
                if let Ok(text) = std::str::from_utf8(bytes) {
                    prefabs.insert(path.clone(), text.to_string());
                }
            } else if path.starts_with("world/regions/")
                && path.ends_with(".region.ron")
                && let Ok(text) = std::str::from_utf8(bytes)
            {
                regions.insert(path.clone(), text.to_string());
            }
        }
    }

    if prefabs.is_empty()
        && regions.is_empty()
        && let Some(reader) = bundle
    {
        for entry in reader.entries() {
            if entry.path.starts_with("world/prefabs/") && entry.path.ends_with(".prefab.ron") {
                if let Some(text) = reader.get_str(&entry.path)? {
                    prefabs.insert(entry.path.clone(), text.to_string());
                }
            } else if entry.path.starts_with("world/regions/")
                && entry.path.ends_with(".region.ron")
                && let Some(text) = reader.get_str(&entry.path)?
            {
                regions.insert(entry.path.clone(), text.to_string());
            }
        }
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"mycelium-world-content-v1");
    for (rel, text) in &prefabs {
        hasher.update(rel.as_bytes());
        hasher.update(&(text.len() as u64).to_le_bytes());
        hasher.update(text.as_bytes());
        world_manager
            .prefabs
            .load_prefab_ron(rel, text)
            .map_err(|e| e.to_string())?;
    }
    for (rel, text) in &regions {
        hasher.update(rel.as_bytes());
        hasher.update(&(text.len() as u64).to_le_bytes());
        hasher.update(text.as_bytes());
        world_manager
            .reload_region_ron(rel, text)
            .map_err(|e| e.to_string())?;
    }

    let loaded_any = !prefabs.is_empty() || !regions.is_empty();
    Ok((loaded_any, *hasher.finalize().as_bytes()))
}

/// Apply authored `world/tuning/<slug>.ron` resource overrides onto `world` (from loose disk,
/// virtual dev overrides, or `game.bundle`) and return an updated `content_manifest_hash` (`DIR-6`).
pub fn load_world_tuning_with_virtual(
    project_root: &Path,
    bundle: Option<&BundleReader>,
    virtual_files: &BTreeMap<String, Arc<[u8]>>,
    world: &mut mycelium_ecs::World,
    base_hash: [u8; 32],
) -> Result<[u8; 32], String> {
    let mut tunings: BTreeMap<String, String> = BTreeMap::new();
    collect_loose_ron(
        project_root,
        &project_root.join("world/tuning"),
        ".ron",
        &mut tunings,
    )?;

    if !virtual_files.is_empty() {
        for (path, bytes) in virtual_files {
            if path.starts_with("world/tuning/")
                && path.ends_with(".ron")
                && let Ok(text) = std::str::from_utf8(bytes)
            {
                tunings.insert(path.clone(), text.to_string());
            }
        }
    }

    if tunings.is_empty()
        && let Some(reader) = bundle
    {
        for entry in reader.entries() {
            if entry.path.starts_with("world/tuning/")
                && entry.path.ends_with(".ron")
                && let Some(text) = reader.get_str(&entry.path)?
            {
                tunings.insert(entry.path.clone(), text.to_string());
            }
        }
    }

    if tunings.is_empty() {
        return Ok(base_hash);
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(&base_hash);
    for (rel, text) in &tunings {
        hasher.update(rel.as_bytes());
        hasher.update(&(text.len() as u64).to_le_bytes());
        hasher.update(text.as_bytes());
        apply_tuning_ron_str(world, rel, text)?;
    }
    Ok(*hasher.finalize().as_bytes())
}

/// Parse one `world/tuning/<slug>.ron` file and patch the corresponding `#[derive(Tune)]` resource on `world`.
pub fn apply_tuning_ron_str(
    world: &mut mycelium_ecs::World,
    rel_path: &str,
    ron_str: &str,
) -> Result<(), String> {
    let slug = rel_path
        .rsplit('/')
        .next()
        .unwrap_or(rel_path)
        .trim_end_matches(".ron");
    if slug.is_empty() {
        return Ok(());
    }
    let val: ron::Value =
        ron::from_str(ron_str).map_err(|e| format!("parsing {rel_path}: {e}"))?;
    let json_val =
        mycelium_world::ron_value_to_json(&val).map_err(|e| format!("decoding {rel_path}: {e}"))?;
    let has_registered = world.tuners().get_by_slug(slug).is_some()
        || mycelium_api::builtin_tuner_bindings()
            .iter()
            .any(|b| b.schema.slug == slug);
    if has_registered {
        world
            .patch_tuner_json(slug, &json_val)
            .map_err(|e| format!("applying {rel_path}: {e}"))?;
    }
    Ok(())
}

fn collect_loose_ron(
    project_root: &Path,
    dir: &Path,
    suffix: &str,
    out: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    if !dir.is_dir() {
        return Ok(());
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_loose_ron(project_root, &path, suffix, out)?;
        } else if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.ends_with(suffix))
        {
            let rel = path
                .strip_prefix(project_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("reading {}: {e}", path.display()))?;
            out.insert(rel, text);
        }
    }
    Ok(())
}

impl EngineRuntime {
    /// Read a shader, RON, or asset text file from dev virtual overrides first, then loose disk,
    /// falling back to `self.bundle_reader` (`PROJ-6`).
    pub fn read_project_text(&self, rel_path: &str) -> Option<String> {
        #[cfg(feature = "dev")]
        if let Some(bytes) = self.virtual_files.get(rel_path)
            && let Ok(text) = std::str::from_utf8(bytes)
        {
            return Some(text.to_string());
        }
        let full = self.project_root.join(rel_path);
        if let Ok(text) = std::fs::read_to_string(&full) {
            return Some(text);
        }
        if let Some(ref reader) = self.bundle_reader {
            return reader.get_str(rel_path).ok().flatten().map(str::to_string);
        }
        let bytes = self.bundle_bytes.as_deref()?;
        let reader = BundleReader::from_slice(bytes).ok()?;
        reader.get_str(rel_path).ok().flatten().map(str::to_string)
    }

    /// Attach a custom [`ServerIo`] transport to this `SimRole::Server` runtime (`NET-2`).
    pub fn attach_net_server(&mut self, io: Box<dyn ServerIo>, mut config: NetServerConfig) {
        if config.content_manifest_hash == [0u8; 32] {
            config.content_manifest_hash = self.content_manifest_hash;
        }
        self.net_server = Some(NetServer::new(io, config));
    }

    /// Attach a custom [`ClientIo`] transport to this `SimRole::Client` runtime (`NET-2`).
    pub fn attach_net_client(&mut self, io: Box<dyn ClientIo>, mut config: NetClientConfig) {
        if config.content_manifest_hash == [0u8; 32] {
            config.content_manifest_hash = self.content_manifest_hash;
        }
        self.net_client = Some(NetClient::new(io, config));
    }

    /// Bind a dual native UDP + WebSocket `ServerIoMux` on this `SimRole::Server` runtime (`NET-2`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn bind_dual_net_server(
        &mut self,
        udp_addr: SocketAddr,
        ws_addr: SocketAddr,
        cookie_key: [u8; 32],
    ) -> Result<(SocketAddr, SocketAddr), String> {
        let (mux, actual_udp, actual_ws) =
            mycelium_sim::bind_dual_server(udp_addr, ws_addr, cookie_key)?;
        self.attach_net_server(
            Box::new(mux),
            NetServerConfig {
                content_manifest_hash: self.content_manifest_hash,
                ..NetServerConfig::default()
            },
        );
        Ok((actual_udp, actual_ws))
    }

    /// Connect this `SimRole::Client` runtime to either a WebSocket URL (`ws://...` / `wss://...`)
    /// or a native UDP `host:port` endpoint (`NET-2`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn connect_net_client(&mut self, endpoint: &str, player_name: &str) -> Result<(), String> {
        let cfg = NetClientConfig {
            content_manifest_hash: self.content_manifest_hash,
            player_name: player_name.to_string(),
            dev_auto_rejoin: cfg!(feature = "dev"),
            ..NetClientConfig::default()
        };
        if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
            let url = normalize_ws_url_for_protocol(endpoint, false);
            let ws = mycelium_sim::connect_ws_client(&url, self.net_now_ms)?;
            self.attach_net_client(Box::new(ws), cfg);
            return Ok(());
        }
        let server_addr = endpoint
            .to_socket_addrs()
            .map_err(|e| format!("resolving `{endpoint}`: {e}"))?
            .next()
            .ok_or_else(|| format!("`{endpoint}` resolved to no socket addresses"))?;
        let bind_addr = if server_addr.is_ipv4() {
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
        } else {
            "[::]:0".parse().expect("valid ipv6 wildcard")
        };
        let nonce = (std::process::id() as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .max(1);
        let udp = mycelium_sim::connect_udp_client(bind_addr, server_addr, self.net_now_ms, nonce)?;
        self.attach_net_client(Box::new(udp), cfg);
        Ok(())
    }

    /// On `wasm32`, inspect `explicit_endpoint`, `?connect=<host:port|ws-url>`, or
    /// `globalThis.__MYCELIUM_CONNECT` and connect over `BrowserWebSocketClient` when present (`PROJ-7`, `NET-2`).
    #[cfg(target_arch = "wasm32")]
    pub fn detect_and_connect_browser_ws(
        &mut self,
        explicit_endpoint: Option<&str>,
        player_name: Option<&str>,
    ) -> Result<bool, String> {
        let Some(raw) = explicit_endpoint
            .map(str::to_string)
            .or_else(read_browser_connect_param)
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(false);
        };
        let page_is_https = web_sys::window()
            .and_then(|w| w.location().protocol().ok())
            .is_some_and(|p| p == "https:");
        let url = normalize_ws_url_for_protocol(&raw, page_is_https);
        let ws = mycelium_sim::connect_browser_ws_client(&url, self.net_now_ms)?;
        let resolved_name = player_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("web-player");
        let cfg = NetClientConfig {
            content_manifest_hash: self.content_manifest_hash,
            player_name: resolved_name.to_string(),
            dev_auto_rejoin: cfg!(feature = "dev"),
            ..NetClientConfig::default()
        };
        self.attach_net_client(Box::new(ws), cfg);
        Ok(true)
    }

    /// Collect active chunk streaming anchors across standalone, client predicted avatar, server players,
    /// Director Mode flycam, and active `AgentView` camera (`WORLD-2`).
    pub(crate) fn collect_streaming_anchors(&self, out: &mut Vec<ChunkCoord>) {
        fn push_unique(out: &mut Vec<ChunkCoord>, chunk: ChunkCoord) {
            if !out.contains(&chunk) {
                out.push(chunk);
            }
        }

        out.clear();
        let mut found_role_anchor = false;
        if let Some(ref client) = self.net_client
            && let Some(avatar) = client.avatar_entity()
            && let Some(wt) = self.world.get_component::<WorldTransform3d>(avatar)
        {
            push_unique(out, wt.chunk);
            found_role_anchor = true;
        }
        if !found_role_anchor && let Some(ref server) = self.net_server {
            let mut avatars = Vec::new();
            server.collect_player_avatars(&mut avatars);
            for eid in avatars {
                if let Some(wt) = self.world.get_component::<WorldTransform3d>(eid) {
                    push_unique(out, wt.chunk);
                    found_role_anchor = true;
                }
            }
        }
        if !found_role_anchor {
            if let Some(gameplay_chunk) = self.primary_gameplay_camera_chunk() {
                push_unique(out, gameplay_chunk);
            }
            push_unique(out, self.primary_anchor_chunk());
        }

        #[cfg(feature = "dev")]
        if self.director_focus.director_active {
            push_unique(out, self.director_focus.camera_chunk);
        }
        #[cfg(all(feature = "dev", feature = "render-3d"))]
        if let Some(ref pose) = self.last_agent_pose {
            push_unique(out, pose.eye.chunk);
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn read_browser_connect_param() -> Option<String> {
    if let Some(win) = web_sys::window()
        && let Ok(search) = win.location().search()
        && let Some(connect) = parse_browser_query_params(&search).connect
    {
        return Some(connect);
    }
    let global = js_sys::global();
    let val = js_sys::Reflect::get(&global, &"__MYCELIUM_CONNECT".into()).ok()?;
    val.as_string()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_browser_query_params_decodes_percent_encoded_connect_and_options() {
        let parsed = parse_browser_query_params(
            "?connect=ws%3A%2F%2F127.0.0.1%3A8802&name=Alice+Smith&compile_jobs=12&control=ws%3A%2F%2F127.0.0.1%3A7778",
        );
        assert_eq!(parsed.connect.as_deref(), Some("ws://127.0.0.1:8802"));
        assert_eq!(parsed.player_name.as_deref(), Some("Alice Smith"));
        assert_eq!(parsed.compile_jobs, Some(12));
        assert!(parsed.has_dev_control);

        let empty_connect = parse_browser_query_params("?connect=&name=%20%20");
        assert_eq!(empty_connect.connect, None);
        assert_eq!(empty_connect.player_name, None);
        assert_eq!(empty_connect.compile_jobs, None);
        assert!(!empty_connect.has_dev_control);
    }

    #[test]
    fn normalize_ws_url_appends_game_ws_when_path_missing() {
        assert_eq!(
            normalize_ws_url_for_protocol("127.0.0.1:8802", false),
            "ws://127.0.0.1:8802/game/ws"
        );
        assert_eq!(
            normalize_ws_url_for_protocol("127.0.0.1:8802", true),
            "wss://127.0.0.1:8802/game/ws"
        );
        assert_eq!(
            normalize_ws_url_for_protocol("ws://127.0.0.1:8802", false),
            "ws://127.0.0.1:8802/game/ws"
        );
        assert_eq!(
            normalize_ws_url_for_protocol("ws://127.0.0.1:8802/", true),
            "ws://127.0.0.1:8802/game/ws"
        );
        assert_eq!(
            normalize_ws_url_for_protocol("wss://play.example.com/custom/ws?token=1", false),
            "wss://play.example.com/custom/ws?token=1"
        );
        assert_eq!(
            normalize_ws_url_for_protocol("  ws://127.0.0.1:8802/game/ws#frag ", false),
            "ws://127.0.0.1:8802/game/ws"
        );
    }
}
