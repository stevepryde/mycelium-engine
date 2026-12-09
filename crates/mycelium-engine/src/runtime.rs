//! Core `EngineRuntime`, dual-linkage `LogicHolder`, and fixed-step execution (`HOT-1`..`HOT-4`, `ECS-8`).

#[cfg(feature = "dev")]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mycelium_api::{LogicVTable, SimRole};
use mycelium_ecs::{MigrationReport, RewindRing, StepOutcome, World};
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
    pub world_seed: u64,
}

impl Default for RuntimeManifest {
    fn default() -> Self {
        Self {
            title: "Mycelium Game".to_string(),
            chunk_size: 32,
            tick_hz: 60,
            sim_radius: 3,
            render_radius: 5,
            world_seed: 1,
        }
    }
}

impl RuntimeManifest {
    /// Load `engine.ron` from `project_root` if present, otherwise return defaults.
    pub fn load_or_default(project_root: &Path) -> Result<Self, String> {
        let path = project_root.join("engine.ron");
        if !path.is_file() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        ron::from_str::<Self>(&text).map_err(|e| format!("parsing {}: {e}", path.display()))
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

/// Dual-linkage gameplay vtable holder: zero-dependency static `&'static LogicVTable` in release/WASM (`ARCH-7`),
/// or hot-swappable `LogicLoader` under `dev-hot` (`HOT-1`).
pub struct LogicHolder {
    #[cfg(feature = "dev-hot")]
    loader: mycelium_loader::LogicLoader,
    #[cfg(not(feature = "dev-hot"))]
    vtable: &'static LogicVTable,
}

impl LogicHolder {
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

/// Complete engine runtime coordinating `World`, `RewindRing`, `FixedClock`, hot-reload, and forks.
pub struct EngineRuntime {
    pub manifest: RuntimeManifest,
    pub project_root: PathBuf,
    pub world: World,
    pub rewind: RewindRing,
    pub clock: FixedClock,
    pub logic: LogicHolder,
    pub paused: bool,
    pub recorded_inputs: Vec<RecordedInputEdge>,
    #[cfg(feature = "dev")]
    pub forks: BTreeMap<String, World>,
    #[cfg(feature = "dev")]
    pub next_fork_id: u64,
    #[cfg(feature = "dev")]
    pub director_focus: mycelium_protocol::DirectorFocusState,
    #[cfg(feature = "dev")]
    pub presented_tuners: Vec<String>,
}

impl EngineRuntime {
    /// Construct a new `EngineRuntime` rooted at `project_root` and bind `vtable`.
    pub fn new(
        vtable: &'static LogicVTable,
        role: SimRole,
        project_root: PathBuf,
    ) -> Result<Self, String> {
        let manifest = RuntimeManifest::load_or_default(&project_root)?;
        Self::with_manifest(vtable, role, project_root, manifest)
    }

    /// Construct a new `EngineRuntime` from an explicit `RuntimeManifest`.
    pub fn with_manifest(
        vtable: &'static LogicVTable,
        role: SimRole,
        project_root: PathBuf,
        manifest: RuntimeManifest,
    ) -> Result<Self, String> {
        let tick_hz = manifest.tick_hz.max(1);
        let mut world = World::new(manifest.world_seed, tick_hz, role);
        world.set_players(&[0]);
        if cfg!(feature = "dev") {
            world.trace_mut().set_enabled(true);
        }
        world.apply_logic_module(vtable)?;

        let mut rewind = RewindRing::new();
        if cfg!(feature = "dev") {
            rewind.record_keyframe(world.snapshot());
        }

        let clock = if role == SimRole::Server {
            FixedClock::with_catch_up(
                tick_hz as f32,
                CatchUp {
                    max_steps_per_frame: 8,
                    max_debt_steps: 16,
                },
            )
        } else {
            FixedClock::with_hz(tick_hz as f32)
        };

        Ok(Self {
            manifest,
            project_root,
            world,
            rewind,
            clock,
            logic: LogicHolder::from_static(vtable),
            paused: false,
            recorded_inputs: Vec::new(),
            #[cfg(feature = "dev")]
            forks: BTreeMap::new(),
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
        })
    }

    /// Set a player input action and log the transition edge.
    pub fn set_player_action(&mut self, player: u32, action: &str, held: bool, value: f32) {
        self.world.set_player_action(player, action, held, value);
        self.recorded_inputs.push(RecordedInputEdge {
            tick: self.world.tick() + 1,
            player,
            action: action.to_string(),
            held,
            value,
        });
    }

    /// Advance the live authoritative world by one fixed step (`HOT-4`, `ECS-8`).
    pub fn step_once(&mut self) -> StepOutcome {
        if cfg!(feature = "dev") {
            let cur_tick = self.world.tick();
            if cur_tick.is_multiple_of(self.rewind.keyframe_interval()) {
                self.rewind.record_keyframe(self.world.snapshot());
            }
            let next_frame = self.world.capture_action_frame(cur_tick + 1);
            let outcome = self.world.step_transactional();
            if matches!(outcome, StepOutcome::Ok { .. }) {
                self.rewind.record_input(next_frame);
            }
            #[cfg(feature = "dev")]
            {
                self.director_focus.tick = self.world.tick();
                self.director_focus.paused = self.paused;
            }
            outcome
        } else {
            self.world.step();
            StepOutcome::Ok {
                tick: self.world.tick(),
            }
        }
    }

    /// Hot-swap a newly compiled `game-logic` `cdylib` generation and run 3-way schema migration (`HOT-2`, `HOT-3`).
    pub fn swap_logic_dylib(
        &mut self,
        generation: u64,
        dylib_path: &Path,
    ) -> Result<MigrationReport, String> {
        let new_vtable = self.logic.swap_dylib(generation, dylib_path)?;
        let report = self.world.apply_logic_module(new_vtable)?;
        if cfg!(feature = "dev") {
            // Re-anchor rewind ring at the post-migration schema layout so future rewinds match the new schemas.
            self.rewind.clear();
            self.rewind.record_keyframe(self.world.snapshot());
        }
        Ok(report)
    }
}
