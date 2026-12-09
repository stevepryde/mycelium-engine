//! `sgl-3d`, `sgl-2d`, `sgl-audio`, and `winit` presentation bridge (`mycelium-render`).

#[cfg(feature = "render-3d")]
pub mod agent_camera;
#[cfg(feature = "render-3d")]
mod agent_observe;
#[cfg(feature = "render-3d")]
pub mod agent_view;
pub mod audio;
pub mod bridge;
#[cfg(feature = "render-3d")]
pub mod chunk_gpu;
pub mod clip_recorder;
#[cfg(feature = "render-3d")]
pub mod deform;
pub mod device;
#[cfg(feature = "render-3d")]
pub mod extract;
#[cfg(feature = "render-3d")]
pub mod lighting;
pub mod offline_audio;
pub mod origin;
#[cfg(feature = "render-3d")]
pub mod primitives;
pub mod readback;
#[cfg(feature = "render-3d")]
pub mod semantic_overlay;
#[cfg(feature = "render-3d")]
pub mod semantic_raster;
#[cfg(feature = "render-3d")]
pub mod shaders;
pub mod staging_ring;
pub mod window;

#[cfg(feature = "render-3d")]
pub use agent_view::{
    AgentCameraPose, ObserveChannel, ObserveOutput, ObservePinMarker, ObservePreset, PickedPixel,
    pick_pixel,
};
pub use audio::AudioBridge;
pub use bridge::RenderBridge;
#[cfg(feature = "render-3d")]
pub use chunk_gpu::{
    ChunkFlushStats, ChunkSceneTable, ChunkUploadBudget, MAX_CHUNK_TRIANGLES_PER_FRAME,
    PreparedChunkUpload, build_chunk_sgl_vertices, prepare_chunk_visual_mesh,
};
pub use clip_recorder::{ClipCaptureReport, encode_clip_artifacts};
#[cfg(feature = "render-3d")]
pub use deform::{DeformationDirtyTracker, PoseAnimator};
pub use device::{RenderDevice, device_descriptor, new_instance, select_non_srgb_surface_format};
#[cfg(feature = "render-3d")]
pub use extract::SceneExtractor;
pub use offline_audio::{
    AudioTelemetry, OfflineAudioBouncer, SAMPLE_RATE_HZ, SilentStretch, VoiceEventLog,
};
pub use origin::{FloatingOriginTracker, InterpolatedPose, PoseInterpolator};
#[cfg(feature = "render-3d")]
pub use primitives::BuiltinPrimitiveModels;
#[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
pub use shaders::compile_scene_pipelines;
#[cfg(all(feature = "render-3d", target_arch = "wasm32"))]
pub use shaders::compile_scene_pipelines_slice;
#[cfg(feature = "render-3d")]
pub use shaders::{CompileStats, ShaderCompileDiagnostic, ShaderRegistry};
pub use staging_ring::TripleStagingRing;
#[cfg(not(target_arch = "wasm32"))]
pub use window::run_window;
pub use window::{FrameCallback, WindowConfig, WindowRunner};
