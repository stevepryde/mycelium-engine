//! Project manifest (`engine.ron`), deterministic replay tape (`.tape.ron`),
//! and zero-compile tactical action / watchpoint schemas (`PROJ-1`, `AGT-9`..`AGT-12`).

use std::collections::BTreeMap;

use glam::Vec3;
use mycelium_schema::{ChunkCoord, InputConfig, default_action_bindings, validate_action_bindings};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

/// Project manifest stored at `engine.ron` in the root of a game repository (`PROJ-1`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineConfig {
    pub title: String,
    pub mcp_port: u16,
    /// Power-of-two chunk edge length in metres (`16..=128`, default `32`).
    pub chunk_size: u32,
    pub tick_hz: u32,
    pub sim_radius: i32,
    pub render_radius: i32,
    pub watchdog_ms: u64,
    pub canvas: (u32, u32),
    pub clear_color: [f32; 3],
    pub world_seed: u64,
    pub actions: BTreeMap<String, Vec<String>>,
    pub input: InputConfig,
    pub roles: BTreeMap<String, RoleConfig>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        let mut roles = BTreeMap::new();
        roles.insert(
            "standalone".to_string(),
            RoleConfig {
                package: "client".to_string(),
                browser: false,
                args: Vec::new(),
            },
        );
        roles.insert(
            "server".to_string(),
            RoleConfig {
                package: "server".to_string(),
                browser: false,
                args: vec!["--port".to_string(), "8801".to_string()],
            },
        );
        roles.insert(
            "client".to_string(),
            RoleConfig {
                package: "client".to_string(),
                browser: false,
                args: vec!["--connect".to_string(), "127.0.0.1:8801".to_string()],
            },
        );
        roles.insert(
            "web".to_string(),
            RoleConfig {
                package: "client".to_string(),
                browser: true,
                args: Vec::new(),
            },
        );

        let actions = default_action_bindings();

        Self {
            title: "Mycelium Game".to_string(),
            mcp_port: 7801,
            chunk_size: 32,
            tick_hz: 60,
            sim_radius: 3,
            render_radius: 5,
            watchdog_ms: 500,
            canvas: (1280, 720),
            clear_color: [0.06, 0.08, 0.12],
            world_seed: 1,
            actions,
            input: InputConfig::default(),
            roles,
        }
    }
}

impl EngineConfig {
    pub fn from_ron_str(text: &str) -> Result<Self, String> {
        let cfg = ron::from_str::<Self>(text).map_err(|e| format!("engine.ron: {e}"))?;
        if !(16..=128).contains(&cfg.chunk_size) || !cfg.chunk_size.is_power_of_two() {
            return Err(format!(
                "engine.ron: `chunk_size` ({}) must be a power of two in 16..=128",
                cfg.chunk_size
            ));
        }
        validate_action_bindings(&cfg.actions).map_err(|e| format!("engine.ron: {e}"))?;
        Ok(cfg)
    }

    pub fn to_ron_pretty(&self) -> Result<String, String> {
        ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default())
            .map_err(|e| e.to_string())
    }
}

/// Process launch role entry in `engine.ron`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoleConfig {
    pub package: String,
    pub browser: bool,
    pub args: Vec<String>,
}

impl Default for RoleConfig {
    fn default() -> Self {
        Self {
            package: "client".to_string(),
            browser: false,
            args: Vec::new(),
        }
    }
}

/// Deterministic input + state-digest regression tape stored in `tapes/*.tape.ron` (`AGT-12`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplayTape {
    pub name: String,
    pub world_seed: u64,
    pub tick_hz: u32,
    pub start_tick: u64,
    pub total_ticks: u64,
    pub inputs: Vec<TickInputEdge>,
    #[serde(default)]
    pub aims: Vec<TickAimSample>,
    /// Recorded only when the game's window inputs change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub presentation: Vec<(u64, mycelium_schema::input::PresentationInput)>,
    pub checkpoints: Vec<DigestCheckpoint>,
}

impl ReplayTape {
    pub fn from_ron_str(text: &str) -> Result<Self, String> {
        ron::from_str::<Self>(text).map_err(|e| format!("invalid .tape.ron: {e}"))
    }

    pub fn to_ron_pretty(&self) -> Result<String, String> {
        ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default())
            .map_err(|e| e.to_string())
    }
}

/// One player action transition recorded on a specific tick (`AGT-12`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TickInputEdge {
    pub tick: u64,
    pub player: u32,
    pub action: String,
    pub held: bool,
    pub value: f32,
}

/// One player aim orientation sample recorded on a specific tick (`AGT-12`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TickAimSample {
    pub tick: u64,
    pub player: u32,
    pub yaw: f32,
    pub pitch: f32,
}

/// Hex-encoded 32-byte `BLAKE3` `World::state_digest()` checkpoint (`ECS-9`, `AGT-12`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigestCheckpoint {
    pub tick: u64,
    pub blake3_hex: String,
}

/// Spatial target reference accepted by MCP tactical and inspection tools (`DIR-4`, `AGT-10`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TargetRef {
    Pin { name: String },
    Entity { id: u64 },
    WorldPos { chunk: ChunkCoord, local: Vec3 },
}

/// Typed watchpoint comparison operator (`AGT-9`, `AGT-10`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Changed,
}

/// Zero-compile watchpoint or assertion predicate evaluated per tick against ECS reflection (`AGT-9`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WatchpointPredicate {
    /// Optional specific `EntityId` raw `u64` (if `None`, matches *any* entity carrying `component`).
    pub entity: Option<u64>,
    pub component: String,
    pub field: String,
    pub op: CompareOp,
    #[serde(default)]
    pub value: Json,
}

/// Closed-loop tactical step executed at 60 Hz by `run_sequence` (`AGT-10`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum TacticalStep {
    Teleport {
        entity: Option<u64>,
        to: TargetRef,
    },
    MoveTo {
        to: TargetRef,
        #[serde(default = "default_arrival_radius")]
        arrival_radius: f32,
        #[serde(default)]
        sprint: bool,
        #[serde(default = "default_timeout_ticks")]
        timeout_ticks: u64,
    },
    LookAt {
        target: TargetRef,
    },
    HoldAction {
        action: String,
        ticks: u64,
        #[serde(default = "default_action_val")]
        value: f32,
    },
    TapAction {
        action: String,
    },
    Interact {
        target: TargetRef,
    },
    WaitTicks {
        ticks: u64,
    },
    WaitUntil {
        predicate: WatchpointPredicate,
        #[serde(default = "default_timeout_ticks")]
        timeout_ticks: u64,
    },
    Assert {
        predicate: WatchpointPredicate,
    },
}

const fn default_arrival_radius() -> f32 {
    0.75
}

const fn default_timeout_ticks() -> u64 {
    600
}

const fn default_action_val() -> f32 {
    1.0
}
