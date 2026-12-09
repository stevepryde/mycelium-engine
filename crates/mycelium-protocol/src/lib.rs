//! Shared control-channel protocol, `engine.ron` manifest, `.tape.ron` replay format,
//! and MCP tool definitions (`mycelium-protocol`).

pub mod config;
pub mod tools;
pub mod wire;

pub use config::{
    CompareOp, DigestCheckpoint, EngineConfig, ReplayTape, RoleConfig, TacticalStep, TargetRef,
    TickInputEdge, WatchpointPredicate,
};
pub use tools::{ToolDef, game_tools};
pub use wire::{
    ContentFile, DirectorFocusState, DirtyTunerValue, ENGINE_VERSION, ENV_CONTROL_URL,
    ENV_DATA_DIR, ENV_PROCESS_ID, GameMessage, Hello, HostMessage, LineageInfo, LogLevel,
    PROTOCOL_VERSION, QUERY_CONTROL_URL, QUERY_PROCESS_ID, RewindClipBookmark, Severity,
    SpatialPin, SpatialZone, ToolContent, ToolOutcome, WireDiagnostic,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_config_default_ron_roundtrips() {
        let cfg = EngineConfig::default();
        let ron_text = cfg.to_ron_pretty().expect("serialize engine.ron");
        let parsed = EngineConfig::from_ron_str(&ron_text).expect("parse engine.ron");
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn replay_tape_ron_roundtrips() {
        let tape = ReplayTape {
            name: "jump_test".into(),
            world_seed: 42,
            tick_hz: 60,
            start_tick: 0,
            total_ticks: 120,
            inputs: vec![TickInputEdge {
                tick: 10,
                player: 1,
                action: "jump".into(),
                held: true,
                value: 1.0,
            }],
            checkpoints: vec![DigestCheckpoint {
                tick: 120,
                blake3_hex: "0123456789abcdef".repeat(4),
            }],
        };
        let encoded = tape.to_ron_pretty().expect("encode tape");
        let decoded = ReplayTape::from_ron_str(&encoded).expect("decode tape");
        assert_eq!(decoded, tape);
    }

    #[test]
    fn game_tools_schemas_are_unique_and_valid_objects() {
        let tools = game_tools();
        assert!(tools.len() >= 18);
        let mut names = std::collections::HashSet::new();
        for t in tools {
            assert!(names.insert(t.name), "duplicate tool {}", t.name);
            assert_eq!(t.input_schema["type"], "object");
        }
    }
}
