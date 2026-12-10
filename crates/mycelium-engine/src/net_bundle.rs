//! Standalone `game.bundle` auto-discovery (`PROJ-6`, `PROJ-7`) and `NetServer` / `NetClient`
//! multiplayer session wiring (`NET-1`..`NET-10`).

use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, ToSocketAddrs};
use std::path::Path;

use mycelium_api::WorldTransform3d;
use mycelium_schema::ChunkCoord;
use mycelium_sim::sgl_net::{ClientIo, ServerIo};
use mycelium_sim::{NetClient, NetClientConfig, NetServer, NetServerConfig};
#[cfg(not(target_arch = "wasm32"))]
use mycelium_world::BUNDLE_FILENAME;
use mycelium_world::{BundleReader, WorldManager};

use crate::runtime::{EngineRuntime, RuntimeManifest};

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
            return ron::from_str::<RuntimeManifest>(text)
                .map_err(|e| format!("parsing bundled engine.ron: {e}"));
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

    if prefabs.is_empty()
        && regions.is_empty()
        && let Some(bytes) = bundle_bytes
    {
        let reader = BundleReader::from_slice(bytes)?;
        reader.verify_hashes()?;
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
    /// Read a shader or asset file from loose disk first, falling back to `self.bundle_reader` (`PROJ-6`).
    pub fn read_project_text(&self, rel_path: &str) -> Option<String> {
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
            let ws = mycelium_sim::connect_ws_client(endpoint, self.net_now_ms)?;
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

    /// On `wasm32`, inspect `explicit_endpoint`, `?connect=<host:port>`, or `globalThis.__MYCELIUM_CONNECT`
    /// and connect over `BrowserWebSocketClient` when present (`PROJ-7`, `NET-2`).
    #[cfg(target_arch = "wasm32")]
    pub fn detect_and_connect_browser_ws(
        &mut self,
        explicit_endpoint: Option<&str>,
    ) -> Result<bool, String> {
        let Some(raw) = explicit_endpoint
            .map(str::to_string)
            .or_else(read_browser_connect_param)
            .filter(|s| !s.trim().is_empty())
        else {
            return Ok(false);
        };
        let url = normalize_ws_url(&raw);
        let ws = mycelium_sim::connect_browser_ws_client(&url, self.net_now_ms)?;
        let cfg = NetClientConfig {
            content_manifest_hash: self.content_manifest_hash,
            player_name: "web-player".to_string(),
            dev_auto_rejoin: cfg!(feature = "dev"),
            ..NetClientConfig::default()
        };
        self.attach_net_client(Box::new(ws), cfg);
        Ok(true)
    }

    /// Collect active chunk streaming anchors across standalone, client predicted avatar, and server players.
    pub(crate) fn collect_streaming_anchors(&self, out: &mut Vec<ChunkCoord>) {
        out.clear();
        if let Some(ref client) = self.net_client
            && let Some(avatar) = client.avatar_entity()
            && let Some(wt) = self.world.get_component::<WorldTransform3d>(avatar)
        {
            out.push(wt.chunk);
            return;
        }
        if let Some(ref server) = self.net_server {
            let mut avatars = Vec::new();
            server.collect_player_avatars(&mut avatars);
            for eid in avatars {
                if let Some(wt) = self.world.get_component::<WorldTransform3d>(eid)
                    && !out.contains(&wt.chunk)
                {
                    out.push(wt.chunk);
                }
            }
            if !out.is_empty() {
                return;
            }
        }
        out.push(self.primary_anchor_chunk());
    }
}

#[cfg(target_arch = "wasm32")]
fn read_browser_connect_param() -> Option<String> {
    if let Some(win) = web_sys::window()
        && let Ok(search) = win.location().search()
    {
        for pair in search.trim_start_matches('?').split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k == "connect"
                && !v.is_empty()
            {
                return Some(v.to_string());
            }
        }
    }
    let global = js_sys::global();
    let val = js_sys::Reflect::get(&global, &"__MYCELIUM_CONNECT".into()).ok()?;
    val.as_string().filter(|s| !s.is_empty())
}

#[cfg(target_arch = "wasm32")]
fn normalize_ws_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        return trimmed.to_string();
    }
    let scheme = web_sys::window()
        .and_then(|w| w.location().protocol().ok())
        .map_or("ws", |p| if p == "https:" { "wss" } else { "ws" });
    if trimmed.contains('/') {
        format!("{scheme}://{trimmed}")
    } else {
        format!("{scheme}://{trimmed}/game/ws")
    }
}
