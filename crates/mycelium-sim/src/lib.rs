//! Fixed-step authoritative simulation runner, kinematic 3D/2D `sgl-physics` movers,
//! `NavAgent3d` crowd steering, and render-pose interpolation (`mycelium-sim`).

pub mod interpolation;
pub mod movers;
pub mod nav_steering;
pub mod net_aoi;
pub mod net_client;
pub mod net_prediction;
pub mod net_quantize;
pub mod net_server;
pub mod net_transport;
pub mod net_wire;
pub mod runner;
pub mod tactical;

pub use interpolation::{
    DEFAULT_TELEPORT_THRESHOLD_3D, PrevPose2d, PrevPose3d, PrevTransformCache,
};
pub use movers::{
    ActorRow2d, ActorRow3d, MoverScratch, PlatformMotionSlot, step_movers_2d, step_movers_3d,
};
pub use nav_steering::{NavSlotState, NavSteeringCache, step_nav_agents_3d};
pub use net_client::{
    BulkChunkDelta, NetClient, NetClientConfig, NetClientState, PredictedAvatarState,
    RemoteEntityPose,
};
pub use net_server::{NetServer, NetServerConfig, NetServerTelemetry};
#[cfg(target_arch = "wasm32")]
pub use net_transport::connect_browser_ws_client;
pub use net_transport::{
    MYCELIUM_UDP_MAGIC, MYCELIUM_WS_MAGIC, MYCELIUM_WS_SUBPROTOCOL, memory_pair,
    mycelium_udp_endpoint_config, mycelium_ws_identity, simulated_udp_client, simulated_udp_pair,
    simulated_udp_server,
};
#[cfg(not(target_arch = "wasm32"))]
pub use net_transport::{
    bind_dual_server, bind_udp_server, bind_ws_server, connect_udp_client, connect_ws_client,
};
pub use net_wire::{
    AoiEntitySpawn, ClientHello, ClientWireMsg, CompactScale, LANE_BULK, LANE_CONTROL,
    LANE_LIFECYCLE, LANE_WORLD_STATE, MAX_MYCELIUM_RELIABLE_BYTES, MYCELIUM_NET_PROTOCOL_VERSION,
    NetActionInput, NetInputFrame, QuantizedDeltaBatch, QuantizedEntityDelta, QuantizedMover3d,
    QuantizedTransform3d, ServerRefused, ServerWelcome, ServerWireMsg, decode_client_msg,
    decode_server_msg, encode_client_msg, encode_client_msg_into_slice, encode_server_msg,
    encode_server_msg_into_slice, mycelium_reliable_config,
};
pub use runner::{FrameStepOutcome, SimRunner};
pub use sgl_net;
pub use tactical::*;
