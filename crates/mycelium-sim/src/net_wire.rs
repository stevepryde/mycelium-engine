//! Wire protocol, weighted DRR lanes, `NetInputFrame` codecs, and message envelopes
//! for Mycelium multiplayer (`NET-2`, `NET-3`, `NET-4`, `NET-8`).

use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, EntityFlags, EntityId, LineageId};
use serde::{Deserialize, Serialize};
use sgl_net::{Lane, LaneConfig, ReliableConfig};

pub use crate::net_quantize::{CompactScale, QuantizedMover3d, QuantizedTransform3d};

/// Current Mycelium network wire protocol version (`NET-3`).
pub const MYCELIUM_NET_PROTOCOL_VERSION: u32 = 1;

/// Maximum reliable payload size (`1 MiB`) supported on `LANE_BULK` (`NET-8`).
pub const MAX_MYCELIUM_RELIABLE_BYTES: usize = 1 << 20;

/// Control lane (weight 8): handshake, `ClientIntent` RPCs, redundant `NetInputFrame` batches.
pub const LANE_CONTROL: Lane = Lane::new(0).expect("lane 0 exists");
/// Lifecycle lane (weight 6): `AoiEnter` spawns + full baselines, `AoiExit` notices.
pub const LANE_LIFECYCLE: Lane = Lane::new(1).expect("lane 1 exists");
/// World-state lane (weight 4): `Unreliable` quantized entity delta datagrams & gameplay events.
pub const LANE_WORLD_STATE: Lane = Lane::new(2).expect("lane 2 exists");
/// Bulk lane (weight 1): dynamic chunk/region stamp deltas up to `1 MiB`.
pub const LANE_BULK: Lane = Lane::new(3).expect("lane 3 exists");

const CLIENT_WIRE_MAGIC: [u8; 4] = *b"MYCC";
const SERVER_WIRE_MAGIC: [u8; 4] = *b"MYCS";
const AXIS_Q_SCALE: f32 = 1024.0;

/// Build the shared 4-lane weighted DRR `ReliableConfig` used by all Mycelium transports (`NET-8`).
#[must_use]
pub fn mycelium_reliable_config() -> ReliableConfig {
    let mut cfg = ReliableConfig {
        max_message_bytes: MAX_MYCELIUM_RELIABLE_BYTES,
        lanes: [LaneConfig::DEFAULT; sgl_net::RELIABLE_LANES],
    };
    cfg.lanes[LANE_CONTROL.index()] = LaneConfig {
        weight: 8,
        outbound_messages: 512,
        outbound_bytes: 512 * 1024,
        inbound_messages: 512,
        inbound_bytes: 512 * 1024,
        unreliable_messages: 512,
        unreliable_bytes: 256 * 1024,
    };
    cfg.lanes[LANE_LIFECYCLE.index()] = LaneConfig {
        weight: 6,
        outbound_messages: 512,
        outbound_bytes: 1 << 20,
        inbound_messages: 512,
        inbound_bytes: 1 << 20,
        unreliable_messages: 128,
        unreliable_bytes: 64 * 1024,
    };
    cfg.lanes[LANE_WORLD_STATE.index()] = LaneConfig {
        weight: 4,
        outbound_messages: 256,
        outbound_bytes: 512 * 1024,
        inbound_messages: 256,
        inbound_bytes: 512 * 1024,
        unreliable_messages: 512,
        unreliable_bytes: 256 * 1024,
    };
    cfg.lanes[LANE_BULK.index()] = LaneConfig {
        weight: 1,
        outbound_messages: 128,
        outbound_bytes: 2 << 20,
        inbound_messages: 128,
        inbound_bytes: 2 << 20,
        unreliable_messages: 64,
        unreliable_bytes: 64 * 1024,
    };
    cfg
}

/// Quantized digital/analog action entry transmitted inside [`NetInputFrame`] (`NET-4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NetActionInput {
    pub action_hash: u64,
    pub held: bool,
    pub value_q16: i16,
}

/// Tick-stamped player input frame transmitted from client to server (`NET-4`).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NetInputFrame {
    pub tick: u64,
    pub yaw_q16: i16,
    pub pitch_q16: i16,
    pub actions: Vec<NetActionInput>,
}

impl NetInputFrame {
    #[must_use]
    pub fn quantize_angle_rad(radians: f32) -> i16 {
        if !radians.is_finite() {
            return 0;
        }
        let wrapped = radians.rem_euclid(core::f32::consts::TAU);
        let signed = if wrapped > core::f32::consts::PI {
            wrapped - core::f32::consts::TAU
        } else {
            wrapped
        };
        ((signed / core::f32::consts::PI) * 32_767.0)
            .round()
            .clamp(-32_767.0, 32_767.0) as i16
    }

    #[must_use]
    pub fn dequantize_angle_rad(q: i16) -> f32 {
        (f32::from(q) / 32_767.0) * core::f32::consts::PI
    }

    #[must_use]
    pub fn quantize_axis(value: f32) -> i16 {
        if !value.is_finite() {
            return 0;
        }
        (value * AXIS_Q_SCALE)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
    }

    #[must_use]
    pub fn dequantize_axis(q: i16) -> f32 {
        f32::from(q) / AXIS_Q_SCALE
    }

    #[must_use]
    pub fn yaw_rad(&self) -> f32 {
        Self::dequantize_angle_rad(self.yaw_q16)
    }

    #[must_use]
    pub fn pitch_rad(&self) -> f32 {
        Self::dequantize_angle_rad(self.pitch_q16)
    }

    /// Capture the current `World` action and `PlayerAim` state for `player` into a quantized [`NetInputFrame`].
    #[must_use]
    pub fn capture_world_player(world: &World, player: u32, tick: u64) -> Self {
        let aim = world.player_aim(player);
        Self::from_world_player(world, player, tick, aim.yaw, aim.pitch)
    }

    /// Capture the current `World` action state for `player` into a quantized [`NetInputFrame`].
    #[must_use]
    pub fn from_world_player(
        world: &World,
        player: u32,
        tick: u64,
        yaw_rad: f32,
        pitch_rad: f32,
    ) -> Self {
        let actions = world
            .player_actions()
            .iter()
            .filter(|a| a.player == player)
            .map(|a| NetActionInput {
                action_hash: a.action_hash,
                held: a.held,
                value_q16: Self::quantize_axis(a.value),
            })
            .collect();
        Self {
            tick,
            yaw_q16: Self::quantize_angle_rad(yaw_rad),
            pitch_q16: Self::quantize_angle_rad(pitch_rad),
            actions,
        }
    }

    /// Apply this input frame's actions and aim to `player` inside `world` in place with zero allocations.
    pub fn apply_to_world(&self, world: &mut World, player: u32) {
        world.apply_network_player_input(
            player,
            self.yaw_rad(),
            self.pitch_rad(),
            self.actions
                .iter()
                .map(|a| (a.action_hash, a.held, Self::dequantize_axis(a.value_q16))),
        );
    }
}

/// Client->server protocol/schema handshake payload (`NET-3`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHello {
    pub protocol_version: u32,
    pub content_manifest_hash: [u8; 32],
    pub schema_digest: [u8; 32],
    pub player_name: String,
}

/// Server->client handshake acceptance payload (`NET-3`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServerWelcome {
    pub protocol_version: u32,
    pub player_id: u32,
    pub avatar_entity: EntityId,
    pub server_tick: u64,
    pub tick_hz: u32,
    pub chunk_size: f32,
    pub schema_digest: [u8; 32],
}

/// Server->client handshake refusal payload (`NET-3`, `NET-10`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerRefused {
    pub reason: String,
    pub server_protocol_version: u32,
    pub server_schema_digest: [u8; 32],
    pub server_content_manifest_hash: [u8; 32],
}

/// Full replicated component baseline for an entity entering a client's chunk AOI (`NET-7`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AoiEntitySpawn {
    pub entity: EntityId,
    pub parent: Option<EntityId>,
    pub flags: EntityFlags,
    pub name: Option<String>,
    pub lineage: LineageId,
    /// `(schema.slug_hash, raw_component_bytes)` pairs for all `REPLICATED` components.
    pub components: Vec<(u64, Vec<u8>)>,
}

/// Per-entity quantized steady-state delta record (`NET-8`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuantizedEntityDelta {
    pub entity: EntityId,
    pub transform: Option<QuantizedTransform3d>,
    pub mover: Option<QuantizedMover3d>,
    pub extra_components: Vec<(u64, Vec<u8>)>,
}

/// Unreliable datagram delta batch strictly bounded to `<= sgl_net::MAX_UNRELIABLE_BYTES` (`NET-8`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuantizedDeltaBatch {
    pub server_tick: u64,
    pub acked_input_tick: u64,
    pub deltas: Vec<QuantizedEntityDelta>,
}

/// Validated client->server wire messages (`NET-4`: inputs & intents only, zero entity state).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ClientWireMsg {
    Hello(ClientHello),
    Inputs(Vec<NetInputFrame>),
    Intent {
        tick: u64,
        slug_hash: u64,
        payload: Vec<u8>,
    },
    ClientAck {
        baseline_tick: u64,
        anchor_chunk: ChunkCoord,
    },
}

/// Authoritative server->client wire messages (`NET-3`, `NET-7`, `NET-8`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ServerWireMsg {
    Welcome(ServerWelcome),
    Refused(ServerRefused),
    AoiEnter(Vec<AoiEntitySpawn>),
    AoiExit(Vec<EntityId>),
    DeltaBatch(QuantizedDeltaBatch),
    BulkChunkDelta {
        chunk: ChunkCoord,
        revision: u64,
        payload: Vec<u8>,
    },
    SoundEvents(Vec<mycelium_api::PlaySoundEvent>),
}

/// Encode a [`ClientWireMsg`] with the client-direction magic prefix.
pub fn encode_client_msg(msg: &ClientWireMsg) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&CLIENT_WIRE_MAGIC);
    let body = postcard::to_allocvec(msg).map_err(|e| format!("client wire encode error: {e}"))?;
    out.extend_from_slice(&body);
    Ok(out)
}

/// Encode a [`ClientWireMsg`] into a caller-supplied stack/scratch buffer with zero allocations.
pub fn encode_client_msg_into_slice<'a>(
    msg: &ClientWireMsg,
    buf: &'a mut [u8],
) -> Result<&'a [u8], String> {
    if buf.len() < CLIENT_WIRE_MAGIC.len() {
        return Err("client wire scratch buffer too small".into());
    }
    buf[..4].copy_from_slice(&CLIENT_WIRE_MAGIC);
    let rest = postcard::to_slice(msg, &mut buf[4..])
        .map_err(|e| format!("client wire encode error: {e}"))?;
    let total = 4 + rest.len();
    Ok(&buf[..total])
}

/// Decode and strictly validate a client-originated packet (rejects wrong magic or trailing bytes).
pub fn decode_client_msg(bytes: &[u8]) -> Result<ClientWireMsg, String> {
    if bytes.len() < 4 || bytes[..4] != CLIENT_WIRE_MAGIC {
        return Err("invalid client wire envelope magic".into());
    }
    let (msg, rest) = postcard::take_from_bytes::<ClientWireMsg>(&bytes[4..])
        .map_err(|e| format!("malformed client wire payload: {e}"))?;
    if !rest.is_empty() {
        return Err("trailing bytes in client wire payload".into());
    }
    Ok(msg)
}

/// Encode a [`ServerWireMsg`] with the server-direction magic prefix.
pub fn encode_server_msg(msg: &ServerWireMsg) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&SERVER_WIRE_MAGIC);
    let body = postcard::to_allocvec(msg).map_err(|e| format!("server wire encode error: {e}"))?;
    out.extend_from_slice(&body);
    Ok(out)
}

/// Encode a [`ServerWireMsg`] into a caller-supplied slice buffer with zero allocations.
pub fn encode_server_msg_into_slice<'a>(
    msg: &ServerWireMsg,
    buf: &'a mut [u8],
) -> Result<&'a [u8], String> {
    if buf.len() < SERVER_WIRE_MAGIC.len() {
        return Err("server wire scratch buffer too small".into());
    }
    buf[..4].copy_from_slice(&SERVER_WIRE_MAGIC);
    let rest = postcard::to_slice(msg, &mut buf[4..])
        .map_err(|e| format!("server wire encode error: {e}"))?;
    let total = 4 + rest.len();
    Ok(&buf[..total])
}

/// Decode and strictly validate a server-originated packet.
pub fn decode_server_msg(bytes: &[u8]) -> Result<ServerWireMsg, String> {
    if bytes.len() < 4 || bytes[..4] != SERVER_WIRE_MAGIC {
        return Err("invalid server wire envelope magic".into());
    }
    let (msg, rest) = postcard::take_from_bytes::<ServerWireMsg>(&bytes[4..])
        .map_err(|e| format!("malformed server wire payload: {e}"))?;
    if !rest.is_empty() {
        return Err("trailing bytes in server wire payload".into());
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_envelope_rejects_server_spoofing_on_client_channel() {
        let spoof = ServerWireMsg::DeltaBatch(QuantizedDeltaBatch {
            server_tick: 1,
            acked_input_tick: 1,
            deltas: Vec::new(),
        });
        let bytes = encode_server_msg(&spoof).expect("encode");
        assert!(decode_client_msg(&bytes).is_err());
    }
}
