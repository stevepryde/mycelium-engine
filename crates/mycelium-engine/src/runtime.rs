//! Core `EngineRuntime`, dual-linkage `LogicHolder`, `WorldManager` + `SimRunner` orchestration,
//! and live `.ron` / `.wgsl` / `cdylib` hot-reload (`HOT-1`..`HOT-4`, `WORLD-1`..`WORLD-5`, `PG-1`..`PG-4`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mycelium_api::{
    Camera3d, Component, LogicVTable, PlayerAim, SimRole, WorldHost, WorldTransform3d,
};
use mycelium_ecs::{MigrationReport, RewindRing, StepOutcome, World};
#[cfg(feature = "dev")]
use mycelium_schema::LineageId;
use mycelium_schema::{
    ChunkCoord, InputConfig, default_action_bindings, fnv1a_64, validate_action_bindings,
};
use mycelium_sim::SimRunner;
#[cfg(feature = "dev")]
use mycelium_world::OriginKind;
use mycelium_world::WorldManager;
use serde::{Deserialize, Serialize};
use sgl_core::time::{CatchUp, FixedClock};

/// Minimal runtime manifest read from `engine.ron` (available even when `mycelium-protocol` is stripped in release, `ARCH-7`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeManifest {
    pub title: String,
    pub chunk_size: u32,
    pub tick_hz: u32,
    pub sim_radius: i32,
    pub render_radius: i32,
    pub canvas: (u32, u32),
    pub world_seed: u64,
    #[serde(default = "default_action_bindings")]
    pub actions: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub input: InputConfig,
}

impl Default for RuntimeManifest {
    fn default() -> Self {
        Self {
            title: "Mycelium Game".to_string(),
            chunk_size: 32,
            tick_hz: 60,
            sim_radius: 2,
            render_radius: 3,
            canvas: (1280, 720),
            world_seed: 1,
            actions: default_action_bindings(),
            input: InputConfig::default(),
        }
    }
}

impl RuntimeManifest {
    /// Parse and validate `engine.ron` text, including action binding token checks.
    pub fn from_ron_str(text: &str) -> Result<Self, String> {
        let manifest =
            ron::from_str::<Self>(text).map_err(|e| format!("parsing engine.ron: {e}"))?;
        validate_action_bindings(&manifest.actions).map_err(|e| format!("engine.ron: {e}"))?;
        Ok(manifest)
    }

    /// Load `engine.ron` from `project_root` if present, otherwise return defaults.
    pub fn load_or_default(project_root: &Path) -> Result<Self, String> {
        let path = project_root.join("engine.ron");
        if !path.is_file() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        Self::from_ron_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// Recorded player action edge for deterministic `.tape.ron` export (`AGT-12`).
#[derive(Clone, Debug)]
pub struct RecordedInputEdge {
    pub tick: u64,
    pub player: u32,
    pub action: String,
    pub held: bool,
    pub value: f32,
}

/// Recorded player aim orientation sample for deterministic `.tape.ron` export (`AGT-12`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecordedAimSample {
    pub tick: u64,
    pub player: u32,
    pub yaw: f32,
    pub pitch: f32,
}

/// Dual-linkage gameplay vtable holder: zero-dependency static `&'static LogicVTable` in release/WASM (`ARCH-7`),
/// or hot-swappable `LogicLoader` under `dev-hot` (`HOT-1`).
#[derive(Clone)]
pub struct LogicHolder {
    #[cfg(feature = "dev-hot")]
    loader: mycelium_loader::LogicLoader,
    #[cfg(not(feature = "dev-hot"))]
    vtable: &'static LogicVTable,
}

impl LogicHolder {
    #[cfg(feature = "dev")]
    pub(crate) fn snapshot(&self) -> Self {
        Self {
            #[cfg(feature = "dev-hot")]
            loader: self.loader.snapshot(),
            #[cfg(not(feature = "dev-hot"))]
            vtable: self.vtable,
        }
    }

    #[must_use]
    pub fn from_static(vtable: &'static LogicVTable) -> Self {
        Self {
            #[cfg(feature = "dev-hot")]
            loader: mycelium_loader::LogicLoader::from_static(vtable),
            #[cfg(not(feature = "dev-hot"))]
            vtable,
        }
    }

    #[must_use]
    pub fn active_vtable(&self) -> &'static LogicVTable {
        #[cfg(feature = "dev-hot")]
        {
            self.loader.active_vtable()
        }
        #[cfg(not(feature = "dev-hot"))]
        {
            self.vtable
        }
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        #[cfg(feature = "dev-hot")]
        {
            self.loader.generation()
        }
        #[cfg(not(feature = "dev-hot"))]
        {
            0
        }
    }

    pub fn swap_dylib(
        &mut self,
        generation: u64,
        dylib_path: &Path,
    ) -> Result<&'static LogicVTable, String> {
        #[cfg(feature = "dev-hot")]
        {
            self.loader
                .swap_dylib(generation, dylib_path)
                .map_err(|e| e.to_string())
        }
        #[cfg(not(feature = "dev-hot"))]
        {
            let _ = (generation, dylib_path);
            Err("cdylib hot-reload requires `dev-hot` feature".to_string())
        }
    }
}

/// Complete engine runtime coordinating `World`, `WorldManager`, `SimRunner`, `RewindRing`, hot-reload, and forks.
pub struct EngineRuntime {
    pub manifest: RuntimeManifest,
    pub project_root: PathBuf,
    pub world: World,
    pub world_manager: WorldManager,
    pub sim: SimRunner,
    pub rewind: RewindRing,
    pub logic: LogicHolder,
    pub paused: bool,
    pub time_scale: f32,
    pub streaming_enabled: bool,
    pub deterministic_sync_streaming: bool,
    pub recorded_inputs: Vec<RecordedInputEdge>,
    pub recorded_aims: Vec<RecordedAimSample>,
    pub input_config_generation: u64,
    pub dirty_shaders: Vec<String>,
    pub dirty_assets: Vec<String>,
    pub synced_chunk_visuals: BTreeMap<ChunkCoord, u64>,
    pub bundle_bytes: Option<Arc<[u8]>>,
    pub bundle_reader: Option<mycelium_schema::BundleReader>,
    pub content_manifest_hash: [u8; 32],
    pub net_server: Option<mycelium_sim::NetServer>,
    pub net_client: Option<mycelium_sim::NetClient>,
    pub net_now_ms: u64,
    anchor_scratch: Vec<ChunkCoord>,
    #[cfg(all(feature = "client", feature = "render-3d"))]
    resident_chunks_scratch: Vec<ChunkCoord>,
    #[cfg(all(feature = "client", feature = "render-3d"))]
    stale_chunks_scratch: Vec<ChunkCoord>,
    #[cfg(feature = "dev")]
    pub virtual_files: BTreeMap<String, Arc<[u8]>>,
    #[cfg(feature = "dev")]
    pub pending_virtual_assets: Vec<(String, Option<Arc<[u8]>>)>,
    #[cfg(feature = "dev")]
    pub agent_status: mycelium_protocol::AgentStatus,
    #[cfg(feature = "dev")]
    pub delivery_errors: std::collections::VecDeque<String>,
    #[cfg(feature = "dev")]
    pub(crate) history: crate::history::DirectorHistory,
    #[cfg(feature = "dev")]
    pub(crate) forks: BTreeMap<String, crate::tools::AgentFork>,
    #[cfg(feature = "dev")]
    pub next_fork_id: u64,
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) workers: Option<crate::tools::Workers>,
    #[cfg(feature = "dev")]
    pub director_focus: mycelium_protocol::DirectorFocusState,
    #[cfg(feature = "dev")]
    pub presented_tuners: Vec<String>,
    #[cfg(feature = "dev")]
    pub tuner_drawer: mycelium_director::TunerDrawer,
    #[cfg(feature = "dev")]
    pub tuner_sync_generation: u64,
    #[cfg(feature = "dev")]
    pub host_compile_errors: usize,
    #[cfg(feature = "dev")]
    pub agent_input_locked: bool,
    #[cfg(feature = "dev")]
    pub agent_view_updated: bool,
    #[cfg(feature = "dev")]
    pub shader_diagnostics: Vec<mycelium_protocol::WireDiagnostic>,
    #[cfg(feature = "dev")]
    pub clip_counter: u64,
    #[cfg(all(feature = "dev", feature = "render-3d"))]
    pub last_agent_pose: Option<mycelium_render::AgentCameraPose>,
    #[cfg(all(feature = "dev", feature = "client", not(target_arch = "wasm32")))]
    pub headless_render: Option<mycelium_render::RenderBridge>,
}

impl EngineRuntime {
    /// Construct a new `EngineRuntime` rooted at `project_root` and bind `vtable`.
    pub fn new(
        vtable: &'static LogicVTable,
        role: SimRole,
        project_root: PathBuf,
    ) -> Result<Self, String> {
        let bundle_reader = crate::net_bundle::discover_bundle_bytes(&project_root)
            .map(|bytes| {
                let reader = mycelium_schema::BundleReader::from_bytes(bytes)?;
                reader.verify_hashes()?;
                Ok::<_, String>(reader)
            })
            .transpose()?;
        let manifest = crate::net_bundle::load_manifest_from_disk_or_bundle_reader(
            &project_root,
            bundle_reader.as_ref(),
        )?;
        Self::with_manifest_and_bundle_and_virtual(
            vtable,
            role,
            project_root,
            manifest,
            bundle_reader,
            BTreeMap::new(),
        )
    }

    /// Construct a new `EngineRuntime` from an explicit `RuntimeManifest`.
    pub fn with_manifest(
        vtable: &'static LogicVTable,
        role: SimRole,
        project_root: PathBuf,
        manifest: RuntimeManifest,
    ) -> Result<Self, String> {
        let bundle_bytes = crate::net_bundle::discover_bundle_bytes(&project_root);
        Self::with_manifest_and_bundle(vtable, role, project_root, manifest, bundle_bytes)
    }

    /// Construct a new `EngineRuntime` with an explicit `RuntimeManifest` and optional `game.bundle` bytes (`PROJ-6`).
    pub fn with_manifest_and_bundle(
        vtable: &'static LogicVTable,
        role: SimRole,
        project_root: PathBuf,
        manifest: RuntimeManifest,
        bundle_bytes: Option<Vec<u8>>,
    ) -> Result<Self, String> {
        let bundle_reader = bundle_bytes
            .map(|bytes| {
                let reader = mycelium_schema::BundleReader::from_bytes(bytes)?;
                reader.verify_hashes()?;
                Ok::<_, String>(reader)
            })
            .transpose()?;
        Self::with_manifest_and_bundle_and_virtual(
            vtable,
            role,
            project_root,
            manifest,
            bundle_reader,
            BTreeMap::new(),
        )
    }

    /// Construct a new `EngineRuntime` with an explicit `RuntimeManifest`, optional pre-verified
    /// `BundleReader`, and initial dev-host virtual files (`PROJ-6`, `ARCH-10`).
    pub fn with_manifest_and_bundle_and_virtual(
        vtable: &'static LogicVTable,
        role: SimRole,
        project_root: PathBuf,
        manifest: RuntimeManifest,
        bundle_reader: Option<mycelium_schema::BundleReader>,
        initial_virtual_files: BTreeMap<String, Arc<[u8]>>,
    ) -> Result<Self, String> {
        let tick_hz = manifest.tick_hz.max(1);
        let chunk_size = (manifest.chunk_size.max(8)) as f32;
        let mut world = World::new(manifest.world_seed, tick_hz, role);
        world.set_viewport_size(glam::Vec2::new(
            manifest.canvas.0.max(1) as f32,
            manifest.canvas.1.max(1) as f32,
        ));
        world.set_players(&[0]);
        world.set_pointer_capture_requested(manifest.input.capture_cursor_on_start);
        if cfg!(feature = "dev") {
            world.trace_mut().set_enabled(true);
        }
        world.apply_logic_module(vtable)?;

        let mut world_manager = WorldManager::new(chunk_size, manifest.world_seed);
        world_manager.set_radii(manifest.sim_radius, manifest.render_radius, 1);
        world_manager.set_procgen_stages(vtable.procgen_stages.to_vec());

        let (has_world_content, base_content_hash) =
            crate::net_bundle::load_world_content_and_hash_with_virtual(
                &project_root,
                bundle_reader.as_ref(),
                &initial_virtual_files,
                &mut world_manager,
            )?;
        let content_manifest_hash = crate::net_bundle::load_world_tuning_with_virtual(
            &project_root,
            bundle_reader.as_ref(),
            &initial_virtual_files,
            &mut world,
            base_content_hash,
        )?;
        let streaming_enabled = !vtable.procgen_stages.is_empty() || has_world_content;

        let clock = match role {
            SimRole::Server => FixedClock::with_catch_up(
                tick_hz as f32,
                CatchUp {
                    max_steps_per_frame: 8,
                    max_debt_steps: 16,
                },
            ),
            SimRole::Client => FixedClock::with_catch_up(
                tick_hz as f32,
                CatchUp {
                    max_steps_per_frame: 4,
                    max_debt_steps: 8,
                },
            ),
            SimRole::Standalone => FixedClock::with_hz(tick_hz as f32),
        };
        let sim = SimRunner::with_clock(clock);

        Ok(Self::from_prepared_world(
            vtable,
            project_root,
            manifest,
            bundle_reader,
            initial_virtual_files,
            content_manifest_hash,
            streaming_enabled,
            world,
            world_manager,
            sim,
        ))
    }

    /// Build an independent runtime around already-prepared simulation state.
    /// Forks use this path to avoid reloading a project's content over the snapshot.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_prepared_world(
        vtable: &'static LogicVTable,
        project_root: PathBuf,
        manifest: RuntimeManifest,
        bundle_reader: Option<mycelium_schema::BundleReader>,
        initial_virtual_files: BTreeMap<String, Arc<[u8]>>,
        content_manifest_hash: [u8; 32],
        streaming_enabled: bool,
        world: World,
        world_manager: WorldManager,
        sim: SimRunner,
    ) -> Self {
        let bundle_arc: Option<Arc<[u8]>> = bundle_reader
            .as_ref()
            .map(mycelium_schema::BundleReader::raw_bytes_arc);
        // A streaming transition can require a snapshot every tick. Keep a full
        // minute even then, including the starting checkpoint.
        let mut rewind = RewindRing::with_config(
            u64::from(world.tick_hz()),
            (world.tick_hz() as usize)
                .saturating_mul(mycelium_ecs::DEFAULT_MAX_KEYFRAMES)
                .saturating_add(1),
        );
        if cfg!(feature = "dev") {
            rewind.record_keyframe(world.snapshot());
        }

        #[cfg(not(feature = "dev"))]
        let _ = initial_virtual_files;

        Self {
            manifest,
            project_root,
            world,
            world_manager,
            sim,
            rewind,
            logic: LogicHolder::from_static(vtable),
            paused: false,
            time_scale: 1.0,
            streaming_enabled,
            deterministic_sync_streaming: cfg!(not(target_arch = "wasm32")),
            recorded_inputs: Vec::new(),
            recorded_aims: Vec::new(),
            input_config_generation: 0,
            dirty_shaders: Vec::new(),
            dirty_assets: Vec::new(),
            synced_chunk_visuals: BTreeMap::new(),
            bundle_bytes: bundle_arc,
            bundle_reader,
            content_manifest_hash,
            net_server: None,
            net_client: None,
            net_now_ms: 0,
            anchor_scratch: Vec::new(),
            #[cfg(all(feature = "client", feature = "render-3d"))]
            resident_chunks_scratch: Vec::new(),
            #[cfg(all(feature = "client", feature = "render-3d"))]
            stale_chunks_scratch: Vec::new(),
            #[cfg(feature = "dev")]
            virtual_files: initial_virtual_files,
            #[cfg(feature = "dev")]
            pending_virtual_assets: Vec::new(),
            #[cfg(feature = "dev")]
            agent_status: Default::default(),
            #[cfg(feature = "dev")]
            delivery_errors: std::collections::VecDeque::new(),
            #[cfg(feature = "dev")]
            history: crate::history::DirectorHistory::default(),
            #[cfg(feature = "dev")]
            forks: BTreeMap::new(),
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            workers: None,
            #[cfg(feature = "dev")]
            next_fork_id: 1,
            #[cfg(feature = "dev")]
            director_focus: mycelium_protocol::DirectorFocusState {
                fov_y_degrees: 60.0,
                camera_forward: glam::Vec3::NEG_Z,
                ..mycelium_protocol::DirectorFocusState::default()
            },
            #[cfg(feature = "dev")]
            presented_tuners: Vec::new(),
            #[cfg(feature = "dev")]
            tuner_drawer: mycelium_director::TunerDrawer::default(),
            #[cfg(feature = "dev")]
            tuner_sync_generation: 0,
            #[cfg(feature = "dev")]
            host_compile_errors: 0,
            #[cfg(feature = "dev")]
            agent_input_locked: false,
            #[cfg(feature = "dev")]
            agent_view_updated: false,
            #[cfg(feature = "dev")]
            shader_diagnostics: Vec::new(),
            #[cfg(feature = "dev")]
            clip_counter: 1,
            #[cfg(all(feature = "dev", feature = "render-3d"))]
            last_agent_pose: None,
            #[cfg(all(feature = "dev", feature = "client", not(target_arch = "wasm32")))]
            headless_render: None,
        }
    }

    /// Active local player ID (assigned multiplayer `NetClient::player_id`, first world player, or `0`).
    #[must_use]
    pub fn local_player_id(&self) -> u32 {
        self.net_client
            .as_ref()
            .and_then(mycelium_sim::NetClient::player_id)
            .or_else(|| self.world.players().first().copied())
            .unwrap_or(0)
    }

    /// Set a player input action and log/coalesce the transition edge if state actually changed.
    pub fn set_player_action(&mut self, player: u32, action: &str, held: bool, value: f32) {
        let hash = fnv1a_64(action.as_bytes());
        let prev_held = WorldHost::action_held(&self.world, player, hash);
        let prev_val = WorldHost::action_value(&self.world, player, hash);
        self.world.set_player_action(player, action, held, value);
        if !cfg!(feature = "dev") {
            return;
        }
        let new_held = WorldHost::action_held(&self.world, player, hash);
        let new_val = WorldHost::action_value(&self.world, player, hash);
        if new_held == prev_held && (new_val - prev_val).abs() <= 1e-6 {
            return;
        }
        let target_tick = self.world.tick() + 1;
        if let Some(existing) = self
            .recorded_inputs
            .iter_mut()
            .rev()
            .take_while(|e| e.tick == target_tick)
            .find(|e| e.player == player && e.action == action)
        {
            existing.held = new_held;
            existing.value = new_val;
        } else {
            self.recorded_inputs.push(RecordedInputEdge {
                tick: target_tick,
                player,
                action: action.to_string(),
                held: new_held,
                value: new_val,
            });
        }
    }

    /// Set absolute player aim orientation and coalesce the sanitized sample into `recorded_aims`.
    pub fn set_player_aim(&mut self, player: u32, yaw: f32, pitch: f32) {
        self.world.set_player_aim(player, yaw, pitch);
        if cfg!(feature = "dev") {
            let aim = self.world.player_aim(player);
            self.record_aim_sample(player, aim);
        }
    }

    /// Increment player aim orientation by `(delta_yaw, delta_pitch)` and coalesce into `recorded_aims`.
    pub fn add_player_aim_delta(
        &mut self,
        player: u32,
        delta_yaw: f32,
        delta_pitch: f32,
    ) -> PlayerAim {
        let aim = self
            .world
            .add_player_aim_delta(player, delta_yaw, delta_pitch);
        if cfg!(feature = "dev") {
            self.record_aim_sample(player, aim);
        }
        aim
    }

    fn record_aim_sample(&mut self, player: u32, aim: PlayerAim) {
        let target_tick = self.world.tick() + 1;
        if let Some(last) = self
            .recorded_aims
            .iter_mut()
            .rev()
            .find(|s| s.player == player)
        {
            if last.tick == target_tick {
                last.yaw = aim.yaw;
                last.pitch = aim.pitch;
                return;
            }
            if last.yaw == aim.yaw && last.pitch == aim.pitch {
                return;
            }
        }
        self.recorded_aims.push(RecordedAimSample {
            tick: target_tick,
            player,
            yaw: aim.yaw,
            pitch: aim.pitch,
        });
    }

    /// Active gameplay `Camera3d` pose `(chunk, local_pos, rotation, fov_y_degrees)`, if any.
    #[must_use]
    pub fn primary_gameplay_camera_pose(
        &self,
    ) -> Option<(ChunkCoord, glam::Vec3, glam::Quat, f32)> {
        let mut best: Option<(i32, ChunkCoord, glam::Vec3, glam::Quat, f32)> = None;
        if let (Some(wt_id), Some(cam_id)) = (
            self.world
                .components()
                .id_by_slug(WorldTransform3d::SCHEMA.slug),
            self.world.components().id_by_slug(Camera3d::SCHEMA.slug),
        ) {
            self.world
                .for_each_read_pages(&[wt_id, cam_id], &[], &mut |_ids, cols| {
                    let wt_col = cols[0];
                    let cam_col = cols[1];
                    let wt_sz = core::mem::size_of::<WorldTransform3d>();
                    let cam_sz = core::mem::size_of::<Camera3d>();
                    let rows = wt_col.len() / wt_sz;
                    for i in 0..rows {
                        let cam =
                            Camera3d::read_component_bytes(&cam_col[i * cam_sz..(i + 1) * cam_sz]);
                        if !cam.active {
                            continue;
                        }
                        let wt = WorldTransform3d::read_component_bytes(
                            &wt_col[i * wt_sz..(i + 1) * wt_sz],
                        );
                        if best.is_none_or(|(p, _, _, _, _)| cam.priority > p) {
                            best = Some((
                                cam.priority,
                                wt.chunk,
                                wt.local_position,
                                wt.rotation,
                                cam.fov_y_degrees,
                            ));
                        }
                    }
                });
        }
        best.map(|(_, chunk, pos, rot, fov)| (chunk, pos, rot, fov))
    }

    /// Primary gameplay `Camera3d` chunk (ignoring Director Mode override).
    #[must_use]
    pub fn primary_gameplay_camera_chunk(&self) -> Option<ChunkCoord> {
        self.primary_gameplay_camera_pose().map(|(c, _, _, _)| c)
    }

    /// Primary streaming anchor chunk (active `Camera3d`, Director camera, or `ChunkCoord::ZERO`).
    #[must_use]
    pub fn primary_anchor_chunk(&self) -> ChunkCoord {
        #[cfg(feature = "dev")]
        if self.director_focus.director_active {
            return self.director_focus.camera_chunk;
        }
        self.primary_gameplay_camera_chunk()
            .unwrap_or(ChunkCoord::ZERO)
    }

    /// Deterministically stream and flush all unloaded chunks around active anchors in sorted order.
    pub fn flush_deterministic_streaming_anchors(&mut self) {
        if !self.streaming_enabled {
            self.world_manager.physics.sync_from_world(&self.world);
            self.world_manager.nav.sync_dynamic_blockers(&self.world);
            self.world_manager
                .hierarchy
                .update(&self.world, self.world_manager.chunk_size);
            return;
        }
        let mut anchors = std::mem::take(&mut self.anchor_scratch);
        self.collect_streaming_anchors(&mut anchors);
        self.flush_unloaded_chunks_sorted(&anchors);
        self.world_manager.update(&mut self.world, &anchors);
        if self.world_manager.pending_chunk_count() > 0 {
            self.world_manager
                .flush_all_pending_for_tests(&mut self.world);
        }
        self.anchor_scratch = anchors;
    }

    fn flush_unloaded_chunks_sorted(&mut self, anchors: &[ChunkCoord]) {
        if anchors.is_empty() {
            return;
        }
        let yr = self.world_manager.y_radius;
        let rr = self.world_manager.render_radius;
        let mut has_unloaded = false;
        'probe: for &anchor in anchors {
            for dy in -yr..=yr {
                for dz in -rr..=rr {
                    for dx in -rr..=rr {
                        let c = ChunkCoord::new(anchor.x + dx, anchor.y + dy, anchor.z + dz);
                        if self.world_manager.chunk_state(c) == mycelium_world::ChunkState::Unloaded
                        {
                            has_unloaded = true;
                            break 'probe;
                        }
                    }
                }
            }
        }
        if !has_unloaded {
            return;
        }
        let mut unloaded = BTreeSet::new();
        for &anchor in anchors {
            for dy in -yr..=yr {
                for dz in -rr..=rr {
                    for dx in -rr..=rr {
                        let c = ChunkCoord::new(anchor.x + dx, anchor.y + dy, anchor.z + dz);
                        if self.world_manager.chunk_state(c) == mycelium_world::ChunkState::Unloaded
                        {
                            unloaded.insert(c);
                        }
                    }
                }
            }
        }
        let primary = anchors[0];
        let mut ordered: Vec<ChunkCoord> = unloaded.into_iter().collect();
        ordered.sort_by_key(|c| {
            let dx = c.x - primary.x;
            let dy = c.y - primary.y;
            let dz = c.z - primary.z;
            (dx * dx + dy * dy + dz * dz, c.x, c.y, c.z)
        });
        for chunk in ordered {
            if self.world_manager.chunk_state(chunk) == mycelium_world::ChunkState::Unloaded {
                self.world_manager.queue_chunk(chunk);
                self.world_manager
                    .flush_all_pending_for_tests(&mut self.world);
            }
        }
    }

    /// Advance the live authoritative world by one fixed step (`HOT-4`, `ECS-8`, `PHYS-4`, `NAV-3`).
    pub fn step_once(&mut self) -> StepOutcome {
        if self.streaming_enabled {
            let mut anchors = std::mem::take(&mut self.anchor_scratch);
            self.collect_streaming_anchors(&mut anchors);
            if self.deterministic_sync_streaming {
                self.flush_unloaded_chunks_sorted(&anchors);
            }
            self.world_manager.update(&mut self.world, &anchors);
            if self.deterministic_sync_streaming && self.world_manager.pending_chunk_count() > 0 {
                self.world_manager
                    .flush_all_pending_for_tests(&mut self.world);
            }
            self.anchor_scratch = anchors;
        } else {
            self.world_manager.physics.sync_from_world(&self.world);
            self.world_manager.nav.sync_dynamic_blockers(&self.world);
            self.world_manager
                .hierarchy
                .update(&self.world, self.world_manager.chunk_size);
        }

        let step_ms = (1_000 / u64::from(self.world.tick_hz().max(1))).max(1);
        self.net_now_ms = self.net_now_ms.saturating_add(step_ms);

        if let Some(mut server) = self.net_server.take() {
            server.step_tick(
                self.net_now_ms,
                &mut self.sim,
                &mut self.world,
                &self.world_manager,
                &self.world_manager,
            );
            self.net_server = Some(server);
            #[cfg(feature = "dev")]
            {
                self.director_focus.tick = self.world.tick();
                self.director_focus.paused = self.paused;
            }
            return StepOutcome::Ok {
                tick: self.world.tick(),
            };
        }

        if let Some(mut client) = self.net_client.take() {
            let pid = client.player_id().unwrap_or(0);
            let aim = self.world.player_aim(pid);
            let local_input = mycelium_sim::NetInputFrame::from_world_player(
                &self.world,
                pid,
                self.world.tick() + 1,
                aim.yaw,
                aim.pitch,
            );
            client.step_tick(
                self.net_now_ms,
                local_input,
                &mut self.sim,
                &mut self.world,
                &self.world_manager,
                &self.world_manager,
            );
            self.net_client = Some(client);
            #[cfg(feature = "dev")]
            {
                self.director_focus.tick = self.world.tick();
                self.director_focus.paused = self.paused;
            }
            return StepOutcome::Ok {
                tick: self.world.tick(),
            };
        }

        #[cfg(feature = "dev")]
        let inputs = (!self.history.skip_recording).then(|| {
            self.record_director_keyframe();
            self.world.capture_action_frame(self.world.tick() + 1)
        });
        let outcome = self.sim.step_tick(
            &mut self.world,
            &self.world_manager,
            &self.world_manager,
            cfg!(feature = "dev"),
        );
        #[cfg(feature = "dev")]
        {
            if let Some(frame) = inputs
                && matches!(outcome, StepOutcome::Ok { .. })
            {
                if self
                    .history
                    .presentation
                    .last()
                    .is_none_or(|(_, p)| *p != frame.presentation)
                {
                    self.history
                        .presentation
                        .push((frame.tick, frame.presentation));
                }
                self.rewind.record_input(frame);
            }
            self.director_focus.tick = self.world.tick();
            self.director_focus.paused = self.paused;
        }
        outcome
    }

    /// Hot-swap a newly compiled `game-logic` `cdylib` generation, run 3-way schema migration,
    /// and invalidate procedural chunks if `procgen_stages` are present (`HOT-2`, `HOT-3`, `PG-4`).
    pub fn swap_logic_dylib(
        &mut self,
        generation: u64,
        dylib_path: &Path,
    ) -> Result<MigrationReport, String> {
        // A rejected schedule or migration must never leave the active
        // callbacks in one generation and a worker's library pin in another.
        let mut logic = self.logic.clone();
        let new_vtable = logic.swap_dylib(generation, dylib_path)?;
        let mut world = self.world.fork();
        world.trace_mut().clone_from(self.world.trace());
        let report = world.apply_logic_module(new_vtable)?;
        #[cfg(feature = "dev")]
        self.invalidate_forks();
        self.world = world;
        self.logic = logic;
        self.world_manager
            .set_procgen_stages(new_vtable.procgen_stages.to_vec());
        if !new_vtable.procgen_stages.is_empty() {
            self.streaming_enabled = true;
            for chunk in self.world_manager.resident_chunks() {
                self.world_manager.queue_chunk(chunk);
            }
        }
        #[cfg(feature = "dev")]
        self.reset_history();
        Ok(report)
    }

    /// Refresh streaming anchors and pump completed background / `wasm32` chunk generation jobs
    /// without advancing gameplay ticks (used while waiting behind a startup loading gate).
    pub fn pump_streaming_without_tick(&mut self) {
        if self.streaming_enabled {
            let mut anchors = std::mem::take(&mut self.anchor_scratch);
            self.collect_streaming_anchors(&mut anchors);
            self.world_manager.update(&mut self.world, &anchors);
            self.anchor_scratch = anchors;
        } else {
            self.world_manager
                .hierarchy
                .update(&self.world, self.world_manager.chunk_size);
        }
    }

    /// Drain inbound `NetClient` handshake/AOI packets without stepping gameplay simulation ticks
    /// so browser WebSocket joins complete concurrently with startup shader compilation.
    pub fn poll_net_during_loading(&mut self, dt_seconds: f32) {
        let delta_ms = (dt_seconds.max(0.0) * 1000.0).round() as u64;
        self.net_now_ms = self.net_now_ms.saturating_add(delta_ms.max(1));
        if let Some(mut client) = self.net_client.take() {
            client.poll_handshake_and_flush(
                self.net_now_ms,
                &mut self.sim,
                &mut self.world,
                &self.world_manager,
                &self.world_manager,
            );
            self.net_client = Some(client);
        }
    }

    /// Reload changed `.prefab.ron`, `.region.ron`, `engine.ron`, `.wgsl`, and hot-reloadable asset
    /// files from virtual overrides, loose disk, or `game.bundle` (`WORLD-4`, `PG-4`, `REN-9`).
    pub fn reload_changed_files(&mut self, paths: &[String]) -> Vec<String> {
        let mut errors = Vec::new();
        for rel in paths {
            if rel.ends_with(".prefab.ron") {
                match self.read_project_text(rel) {
                    Some(text) => {
                        if let Err(e) = self.world_manager.prefabs.reload_prefab_ron(
                            rel,
                            &text,
                            &mut self.world,
                            &mut self.world_manager.lineage,
                        ) {
                            errors.push(e.to_string());
                        }
                    }
                    None => errors.push(format!("reading {rel}: file not found")),
                }
            } else if rel.ends_with(".region.ron") {
                match self.read_project_text(rel) {
                    Some(text) => match self.world_manager.reload_region_ron(rel, &text) {
                        Ok(_) => self.streaming_enabled = true,
                        Err(e) => errors.push(e.to_string()),
                    },
                    None => errors.push(format!("reading {rel}: file not found")),
                }
            } else if rel.starts_with("world/tuning/") && rel.ends_with(".ron") {
                match self.read_project_text(rel) {
                    Some(text) => {
                        if let Err(e) =
                            crate::net_bundle::apply_tuning_ron_str(&mut self.world, rel, &text)
                        {
                            errors.push(e);
                        }
                    }
                    None => errors.push(format!("reading {rel}: file not found")),
                }
            } else if rel.ends_with(".wgsl") {
                self.dirty_shaders.push(rel.clone());
            } else if rel == "engine.ron" || rel.ends_with("/engine.ron") {
                match self.read_project_text(rel) {
                    Some(text) => match ron::from_str::<RuntimeManifest>(&text) {
                        Ok(new_manifest) => {
                            if let Err(e) = validate_action_bindings(&new_manifest.actions) {
                                errors.push(format!("engine.ron: {e}"));
                            } else {
                                self.manifest = new_manifest;
                                self.input_config_generation =
                                    self.input_config_generation.wrapping_add(1);
                            }
                        }
                        Err(e) => errors.push(format!("parsing {rel}: {e}")),
                    },
                    None => errors.push(format!("reading {rel}: file not found")),
                }
            } else if is_hot_reloadable_asset(rel) {
                self.dirty_assets.push(rel.clone());
            }
        }
        #[cfg(feature = "dev")]
        if paths.iter().any(|p| {
            p.ends_with(".prefab.ron")
                || p.ends_with(".region.ron")
                || p.starts_with("world/tuning/")
                || p.ends_with("engine.ron")
        }) {
            // Changed gameplay data cannot be deterministically replayed over older snapshots.
            self.reset_history();
        }
        errors
    }

    /// Enumerate initial `shaders/**/*.wgsl` paths across virtual dev overrides, `game.bundle`,
    /// and loose disk `shaders/` so startup `LoadingGate` precompiles custom shaders (`REN-9`).
    #[must_use]
    pub fn collect_initial_shader_paths(&self) -> Vec<String> {
        let mut paths = BTreeSet::new();
        #[cfg(feature = "dev")]
        for key in self.virtual_files.keys() {
            if key.starts_with("shaders/") && key.ends_with(".wgsl") {
                paths.insert(key.clone());
            }
        }
        if let Some(ref reader) = self.bundle_reader {
            for entry in reader.entries() {
                if entry.path.starts_with("shaders/") && entry.path.ends_with(".wgsl") {
                    paths.insert(entry.path.clone());
                }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        collect_loose_wgsl(
            &self.project_root,
            &self.project_root.join("shaders"),
            &mut paths,
        );
        paths.into_iter().collect()
    }

    /// Bind this runtime's project root, shared zero-copy `game.bundle`, dev virtual files,
    /// and initial custom WGSL shaders onto `bridge` (`PROJ-6`, `REN-9`).
    #[cfg(feature = "client")]
    pub fn configure_render_bridge(&mut self, bridge: &mut mycelium_render::RenderBridge) {
        bridge.assets.set_project_root(&self.project_root);
        if let Some(ref reader) = self.bundle_reader {
            bridge.assets.set_bundle(reader.clone());
        }
        #[cfg(feature = "dev")]
        {
            for (path, bytes) in &self.virtual_files {
                bridge.assets.insert_virtual(path, Arc::clone(bytes));
            }
            for (path, maybe_bytes) in self.pending_virtual_assets.drain(..) {
                if let Some(bytes) = maybe_bytes {
                    bridge.assets.insert_virtual(&path, bytes);
                } else {
                    bridge.assets.remove_virtual(&path);
                }
            }
        }
        #[cfg(feature = "render-3d")]
        bridge.sync_procedural_models(
            self.logic.generation(),
            self.logic.active_vtable().procedural_models,
        );
        #[cfg(feature = "render-3d")]
        for rel in self.collect_initial_shader_paths() {
            let asset = bridge.assets.register_path(&rel);
            let wgsl = bridge
                .assets
                .load_utf8(asset)
                .ok()
                .or_else(|| self.read_project_text(&rel));
            if let Some(wgsl) = wgsl {
                let res = if wgsl.contains("fn hdr_effect") {
                    bridge
                        .shaders
                        .register_or_reload_hdr_effect(&mut bridge.scene, asset, &rel, &wgsl)
                        .map(|_| ())
                } else if wgsl.contains("fn sky_layer") {
                    bridge
                        .shaders
                        .register_or_reload_sky_layer(&mut bridge.scene, asset, &rel, &wgsl)
                        .map(|_| ())
                } else if wgsl.contains("fn ray_emission") {
                    bridge.invalidate_ray_emission_shader(asset);
                    Ok(())
                } else {
                    bridge
                        .shaders
                        .register_or_reload_surface_shader(
                            &mut bridge.scene,
                            &bridge.device.queue,
                            asset,
                            &rel,
                            &wgsl,
                        )
                        .map(|_| ())
                };
                if let Err(diag) = res {
                    #[cfg(feature = "dev")]
                    self.shader_diagnostics
                        .push(mycelium_protocol::WireDiagnostic {
                            severity: mycelium_protocol::Severity::Error,
                            message: diag.to_string(),
                            file: Some(rel),
                            line: diag.line,
                            column: diag.column,
                        });
                    #[cfg(not(feature = "dev"))]
                    let _ = diag;
                }
            }
        }
    }

    /// Forward queued dirty disk paths and dev-host virtual file updates to `bridge.assets`.
    #[cfg(feature = "client")]
    pub fn sync_dirty_assets_to_bridge(&mut self, bridge: &mut mycelium_render::RenderBridge) {
        #[cfg(feature = "dev")]
        if !self.pending_virtual_assets.is_empty() {
            for (path, maybe_bytes) in self.pending_virtual_assets.drain(..) {
                if let Some(bytes) = maybe_bytes {
                    bridge.assets.insert_virtual(&path, bytes);
                } else {
                    bridge.assets.remove_virtual(&path);
                }
            }
        }
        if !self.dirty_assets.is_empty() {
            bridge.assets.notify_paths_changed(&self.dirty_assets);
            self.dirty_assets.clear();
        }
    }

    /// Queue newly generated chunk visual meshes, forward hot-reloaded assets/shaders, and evict
    /// unloaded chunks on `RenderBridge` with zero steady-state allocations (`ARCH-4`, `REN-4`, `REN-8`, `REN-9`).
    #[cfg(all(feature = "client", feature = "render-3d"))]
    pub fn sync_chunks_to_render_bridge(
        &mut self,
        bridge: &mut mycelium_render::RenderBridge,
    ) -> Result<(), String> {
        self.sync_dirty_assets_to_bridge(bridge);
        #[cfg(feature = "dev")]
        {
            bridge.set_history_tick(self.history_tick(), self.world.tick(), self.world.tick_hz());
            bridge.sync_assets_and_dirty(self.viewed_world());
        }
        #[cfg(not(feature = "dev"))]
        bridge.sync_assets_and_dirty(&self.world);
        bridge.sync_procedural_models(
            self.logic.generation(),
            self.logic.active_vtable().procedural_models,
        );

        if !self.dirty_shaders.is_empty() {
            let mut dirty = std::mem::take(&mut self.dirty_shaders);
            for rel in dirty.drain(..) {
                let asset = bridge.assets.register_path(&rel);
                let wgsl = bridge
                    .assets
                    .load_utf8(asset)
                    .ok()
                    .or_else(|| self.read_project_text(&rel));
                if let Some(wgsl) = wgsl {
                    let res = if wgsl.contains("fn hdr_effect") {
                        bridge
                            .shaders
                            .register_or_reload_hdr_effect(&mut bridge.scene, asset, &rel, &wgsl)
                            .map(|_| ())
                    } else if wgsl.contains("fn sky_layer") {
                        bridge
                            .shaders
                            .register_or_reload_sky_layer(&mut bridge.scene, asset, &rel, &wgsl)
                            .map(|_| ())
                    } else if wgsl.contains("fn ray_emission") {
                        bridge.invalidate_ray_emission_shader(asset);
                        Ok(())
                    } else {
                        bridge
                            .shaders
                            .register_or_reload_surface_shader(
                                &mut bridge.scene,
                                &bridge.device.queue,
                                asset,
                                &rel,
                                &wgsl,
                            )
                            .map(|_| ())
                    };
                    match res {
                        Ok(()) => {
                            bridge
                                .precompiler
                                .request(mycelium_render::PrecompileMode::BackgroundWarm);
                        }
                        Err(diag) => {
                            #[cfg(feature = "dev")]
                            self.shader_diagnostics
                                .push(mycelium_protocol::WireDiagnostic {
                                    severity: mycelium_protocol::Severity::Error,
                                    message: diag.to_string(),
                                    file: Some(rel),
                                    line: diag.line,
                                    column: diag.column,
                                });
                            #[cfg(not(feature = "dev"))]
                            let _ = diag;
                        }
                    }
                }
            }
            self.dirty_shaders = dirty;
        }

        #[cfg(feature = "dev")]
        let reload = std::mem::take(&mut self.history.invalidate_chunks);
        #[cfg(not(feature = "dev"))]
        let reload = false;
        #[cfg(feature = "dev")]
        let manager = self.history.manager().unwrap_or(&self.world_manager);
        #[cfg(not(feature = "dev"))]
        let manager = &self.world_manager;
        manager.collect_resident_chunks_into(&mut self.resident_chunks_scratch);
        let mut failure = None;
        self.stale_chunks_scratch.clear();
        for &chunk in self.synced_chunk_visuals.keys() {
            if manager.chunk_state(chunk) != mycelium_world::ChunkState::Resident {
                self.stale_chunks_scratch.push(chunk);
            }
        }
        for idx in 0..self.stale_chunks_scratch.len() {
            let chunk = self.stale_chunks_scratch[idx];
            self.synced_chunk_visuals.remove(&chunk);
            if let Err(err) = bridge.chunks.evict_chunk(&mut bridge.scene, chunk) {
                failure.get_or_insert(err);
            }
        }
        if !self.stale_chunks_scratch.is_empty() {
            bridge.release_unused_materials();
        }
        let default_mat = bridge.chunks.default_material();
        let ray_data = bridge.scene.ray_data();
        'chunks: for idx in 0..self.resident_chunks_scratch.len() {
            let chunk = self.resident_chunks_scratch[idx];
            let Some(meshes) = manager.chunk_visuals(chunk) else {
                continue;
            };
            let Some(first) = meshes.first() else {
                if self.synced_chunk_visuals.remove(&chunk).is_some()
                    || bridge.chunks.has_chunk(chunk)
                {
                    let _ = bridge.chunks.evict_chunk(&mut bridge.scene, chunk);
                }
                continue;
            };
            if !reload && self.synced_chunk_visuals.get(&chunk).copied() == Some(first.generation) {
                continue;
            }
            let mut submeshes = Vec::with_capacity(meshes.len());
            for mesh in meshes {
                let mat = match bridge.materials.resolve_for_chunk_mesh(
                    &mut bridge.assets,
                    &mut bridge.scene,
                    &bridge.device.device,
                    &bridge.device.queue,
                    mesh,
                    default_mat,
                ) {
                    Ok(id) => id,
                    Err(err) => {
                        failure.get_or_insert_with(|| {
                            format!("chunk {chunk:?} material {:?}: {err}", mesh.material_key)
                        });
                        continue 'chunks;
                    }
                };
                submeshes.push((mesh.clone(), mat));
            }
            bridge
                .chunks
                .submit_chunk_meshes(chunk, first.generation, submeshes, ray_data);
            self.synced_chunk_visuals.insert(chunk, first.generation);
        }

        bridge.report_chunk_error(failure.as_deref());
        failure.map_or(Ok(()), Err)
    }

    #[cfg(feature = "dev")]
    #[must_use]
    pub fn resolve_lineage_info(&self, id: LineageId) -> mycelium_protocol::LineageInfo {
        Self::lineage_in(&self.world_manager, id)
    }

    #[cfg(feature = "dev")]
    #[must_use]
    pub fn resolve_viewed_lineage_info(&self, id: LineageId) -> mycelium_protocol::LineageInfo {
        Self::lineage_in(self.viewed_manager(), id)
    }

    #[cfg(feature = "dev")]
    fn lineage_in(manager: &WorldManager, id: LineageId) -> mycelium_protocol::LineageInfo {
        match manager.lineage.origin(id) {
            None | Some(OriginKind::Dynamic) => mycelium_protocol::LineageInfo::Dynamic,
            Some(OriginKind::Prefab {
                file,
                prefab_slug,
                key_path,
            }) => mycelium_protocol::LineageInfo::Prefab {
                file: file.clone(),
                prefab_slug: prefab_slug.clone(),
                key_path: key_path
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect(),
            },
            Some(OriginKind::RegionStamp {
                file,
                region_slug,
                stamp_key,
                target,
            }) => mycelium_protocol::LineageInfo::RegionStamp {
                file: file.clone(),
                region_slug: region_slug.clone(),
                stamp_key: stamp_key.clone(),
                target: target.clone(),
            },
            Some(OriginKind::ProcGen {
                stage_slug,
                chunk,
                rule_tag,
                instance_seed,
            }) => mycelium_protocol::LineageInfo::ProcGen {
                stage_slug: stage_slug.clone(),
                chunk: *chunk,
                rule_tag: rule_tag.clone(),
                instance_seed: *instance_seed,
            },
        }
    }

    #[cfg(feature = "dev")]
    pub(crate) fn mesh_path(world: &World, eid: mycelium_schema::EntityId) -> Option<&str> {
        let mesh = world.get_component::<mycelium_api::Mesh3d>(eid)?;
        world
            .arena()
            .resolve_asset_path(mesh.asset)
            .filter(|s| !s.is_empty())
    }

    /// Compute the global-metre world AABB `(min, max)` of `eid` from `Collider3d` or `WorldTransform3d` scale (`DIR-4`, `AGT-5`).
    #[cfg(feature = "dev")]
    #[must_use]
    pub fn compute_entity_world_aabb(
        &self,
        world: &World,
        eid: mycelium_schema::EntityId,
        use_hierarchy: bool,
    ) -> Option<([f32; 3], [f32; 3])> {
        Self::entity_aabb_in(&self.world_manager, world, eid, use_hierarchy)
    }

    #[cfg(feature = "dev")]
    pub(crate) fn entity_aabb_in(
        manager: &WorldManager,
        world: &World,
        eid: mycelium_schema::EntityId,
        use_hierarchy: bool,
    ) -> Option<([f32; 3], [f32; 3])> {
        let cs = manager.chunk_size;
        let (chunk, local_pos, rotation, scale) =
            if use_hierarchy && let Some(cached) = manager.hierarchy.get(eid) {
                (
                    cached.position.chunk,
                    cached.position.local,
                    cached.rotation,
                    cached.scale,
                )
            } else {
                let mut wt = world.get_component::<WorldTransform3d>(eid)?;
                wt.normalize(cs);
                (wt.chunk, wt.local_position, wt.rotation, wt.scale)
            };
        let chunk_origin = glam::Vec3::new(
            (chunk.x as f32) * cs,
            (chunk.y as f32) * cs,
            (chunk.z as f32) * cs,
        );
        let (center_global, half) =
            if let Some(col) = world.get_component::<mycelium_api::Collider3d>(eid) {
                let wt = WorldTransform3d {
                    chunk,
                    local_position: local_pos,
                    rotation,
                    scale,
                    ..WorldTransform3d::default()
                };
                let sgl = mycelium_world::build_sgl_collider3d(eid.raw(), &wt, &col);
                (chunk_origin + sgl.position, sgl.shape.half_extents())
            } else {
                let half_local = 0.5 * scale.abs();
                let rot = glam::Mat3::from_quat(rotation);
                let oriented_half = rot.x_axis.abs() * half_local.x
                    + rot.y_axis.abs() * half_local.y
                    + rot.z_axis.abs() * half_local.z;
                (chunk_origin + local_pos, oriented_half)
            };
        let min = center_global - half;
        let max = center_global + half;
        Some(([min.x, min.y, min.z], [max.x, max.y, max.z]))
    }

    /// Resolve the deterministic connected NavMesh island index (`0..island_count`) at `pos`, if walkable (`DIR-4`).
    #[cfg(feature = "dev")]
    #[must_use]
    pub fn nav_island_at(&self, pos: mycelium_api::WorldPos3d) -> Option<u32> {
        Self::island_in(&self.world_manager, pos)
    }

    #[cfg(feature = "dev")]
    fn island_in(manager: &WorldManager, mut pos: mycelium_api::WorldPos3d) -> Option<u32> {
        pos.normalize(manager.chunk_size);
        let tile = manager.nav.tiles.get(&(0, pos.chunk))?;
        let cell_idx =
            tile.find_nearest_cell(pos.local, mycelium_director::PIN_NAV_SEARCH_RADIUS)?;
        let target_comp = tile.cells[cell_idx as usize].component_id;
        if target_comp == u32::MAX {
            return None;
        }

        let mut nodes: Vec<(ChunkCoord, u32)> = Vec::new();
        for (&(pid, chunk), t) in &manager.nav.tiles {
            if pid != 0 {
                continue;
            }
            for c in &t.cells {
                if !c.blocked && c.component_id != u32::MAX {
                    nodes.push((chunk, c.component_id));
                }
            }
        }
        nodes.sort_by_key(|&(c, comp)| (c.x, c.y, c.z, comp));
        nodes.dedup();
        let target_idx = nodes
            .binary_search_by_key(
                &(pos.chunk.x, pos.chunk.y, pos.chunk.z, target_comp),
                |&(c, comp)| (c.x, c.y, c.z, comp),
            )
            .ok()?;

        let mut parent: Vec<usize> = (0..nodes.len()).collect();
        fn find(parent: &mut [usize], mut x: usize) -> usize {
            while parent[x] != x {
                parent[x] = parent[parent[x]];
                x = parent[x];
            }
            x
        }

        for (&(pid, chunk), t) in &manager.nav.tiles {
            if pid != 0 {
                continue;
            }
            for portal in &t.portals {
                let comp_a = t.cells[portal.rep_cell as usize].component_id;
                let Some(n_tile) = manager.nav.tiles.get(&(0, portal.neighbor_chunk)) else {
                    continue;
                };
                for &np_id in &portal.neighbor_portals {
                    let comp_b =
                        n_tile.cells[n_tile.portals[np_id as usize].rep_cell as usize].component_id;
                    if let (Ok(a), Ok(b)) = (
                        nodes.binary_search_by_key(
                            &(chunk.x, chunk.y, chunk.z, comp_a),
                            |&(c, cm)| (c.x, c.y, c.z, cm),
                        ),
                        nodes.binary_search_by_key(
                            &(
                                portal.neighbor_chunk.x,
                                portal.neighbor_chunk.y,
                                portal.neighbor_chunk.z,
                                comp_b,
                            ),
                            |&(c, cm)| (c.x, c.y, c.z, cm),
                        ),
                    ) {
                        let ra = find(&mut parent, a);
                        let rb = find(&mut parent, b);
                        if ra != rb {
                            if ra < rb {
                                parent[rb] = ra;
                            } else {
                                parent[ra] = rb;
                            }
                        }
                    }
                }
            }
        }

        for link in &manager.nav.links {
            if link.profile_id != 0 || (!link.active && !link.traversable_in_audit) {
                continue;
            }
            let (Some(s_tile), Some(e_tile)) = (
                manager.nav.tiles.get(&(0, link.start_chunk)),
                manager.nav.tiles.get(&(0, link.end_chunk)),
            ) else {
                continue;
            };
            let (Some(sc), Some(ec)) = (
                s_tile.cells.get(link.start_cell as usize),
                e_tile.cells.get(link.end_cell as usize),
            ) else {
                continue;
            };
            if let (Ok(a), Ok(b)) = (
                nodes.binary_search_by_key(
                    &(
                        link.start_chunk.x,
                        link.start_chunk.y,
                        link.start_chunk.z,
                        sc.component_id,
                    ),
                    |&(c, cm)| (c.x, c.y, c.z, cm),
                ),
                nodes.binary_search_by_key(
                    &(
                        link.end_chunk.x,
                        link.end_chunk.y,
                        link.end_chunk.z,
                        ec.component_id,
                    ),
                    |&(c, cm)| (c.x, c.y, c.z, cm),
                ),
            ) {
                let ra = find(&mut parent, a);
                let rb = find(&mut parent, b);
                if ra != rb {
                    if ra < rb {
                        parent[rb] = ra;
                    } else {
                        parent[ra] = rb;
                    }
                }
            }
        }

        let target_root = find(&mut parent, target_idx);
        let mut roots: Vec<usize> = (0..nodes.len()).map(|i| find(&mut parent, i)).collect();
        roots.sort_unstable();
        roots.dedup();
        roots.binary_search(&target_root).ok().map(|id| id as u32)
    }

    /// Enrich a placed [`mycelium_protocol::SpatialPin`] with `global_pos`, `components`, `world_aabb`, and `nav_island` (`DIR-4`).
    #[cfg(feature = "dev")]
    pub fn enrich_spatial_pin(&self, pin: &mut mycelium_protocol::SpatialPin, chunk_size: f32) {
        let pos = mycelium_api::WorldPos3d::new(pin.chunk, pin.local_pos);
        pin.global_pos = Some(mycelium_director::compute_global_pos(pos, chunk_size));
        let (world, manager) = self.viewed_parts();
        pin.nav_island = Self::island_in(manager, pos);
        if let Some(raw_eid) = pin.entity
            && let Some(eid) = mycelium_schema::EntityId::from_raw(raw_eid)
        {
            pin.asset_path = Self::mesh_path(world, eid).map(str::to_owned);
            pin.world_aabb = Self::entity_aabb_in(manager, world, eid, true);
            pin.components = world
                .inspect_entity_json(eid)
                .and_then(|mut v| v.get_mut("components").map(serde_json::Value::take));
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn collect_loose_wgsl(project_root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
    if !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_loose_wgsl(project_root, &path, out);
        } else if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.ends_with(".wgsl"))
        {
            let rel = path
                .strip_prefix(project_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(rel);
        }
    }
}

fn is_hot_reloadable_asset(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    if lower.ends_with(".mat.ron") {
        return true;
    }
    let Some((_, ext)) = lower.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext,
        "png"
            | "jpg"
            | "jpeg"
            | "ktx2"
            | "hdr"
            | "glb"
            | "gltf"
            | "wav"
            | "mp3"
            | "ogg"
            | "flac"
            | "ttf"
            | "otf"
    )
}
