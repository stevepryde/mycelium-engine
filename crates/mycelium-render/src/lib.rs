//! `sgl-3d`, `sgl-2d`, `sgl-audio`, and `winit` presentation bridge (`mycelium-render`).

#[cfg(feature = "render-3d")]
pub mod agent_camera;
#[cfg(feature = "render-3d")]
mod agent_observe;
#[cfg(feature = "render-3d")]
pub mod agent_view;
pub mod asset_source;
pub mod audio;
pub mod bitmap_font;
pub mod bridge;
#[cfg(feature = "render-3d")]
pub mod chunk_gpu;
#[cfg(feature = "render-3d")]
pub mod cinematic_capture;
#[cfg(feature = "render-3d")]
pub use cinematic_capture::{CinematicCaptureConfig, CinematicCapturer, CinematicStillResult};
pub mod clip_recorder;
#[cfg(feature = "render-3d")]
pub mod decal_atlas;
#[cfg(feature = "render-3d")]
pub mod deform;
pub mod device;
#[cfg(feature = "render-3d")]
pub mod extract;
#[cfg(feature = "render-3d")]
pub mod extract_effects;
#[cfg(feature = "render-3d")]
mod extract_fog_fields;
#[cfg(feature = "render-3d")]
mod extract_fx;
#[cfg(feature = "render-3d")]
mod extract_ocean;
#[cfg(feature = "render-3d")]
mod extract_particles;
#[cfg(feature = "render-3d")]
mod extract_ray_emission;
#[cfg(feature = "render-3d")]
mod extract_water;
#[cfg(feature = "render-3d")]
pub mod glb_loader;
pub mod hud_2d;
pub mod input;
#[cfg(feature = "render-3d")]
pub mod lighting;
#[cfg(feature = "render-3d")]
pub mod materials;
pub mod offline_audio;
pub mod origin;
#[cfg(feature = "render-3d")]
mod preload;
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
    AgentCameraPose, ObserveChannel, ObserveOutput, ObservePinMarker, ObservePreset,
    ObserveZoneMarker, PickedPixel, pick_pixel, pick_pixel_with_world,
};
pub use asset_source::{AssetBytes, AssetOrigin, AssetRevision, AssetSource, AssetSourceError};
pub use audio::AudioBridge;
pub use bitmap_font::{draw_text_5x7, glyph_5x7};
pub use bridge::{AGENT_PIP_HEIGHT, AGENT_PIP_WIDTH, RenderBridge, RenderStatus};
#[cfg(feature = "render-3d")]
pub use chunk_gpu::{
    ChunkFlushStats, ChunkSceneTable, ChunkUploadBudget, MAX_CHUNK_TRIANGLES_PER_FRAME,
    PreparedChunkUpload, build_chunk_sgl_vertices, prepare_chunk_visual_mesh,
    prepare_chunk_visual_meshes,
};
pub use clip_recorder::{
    ClipCaptureReport, build_contact_sheet, build_contact_sheet_stamped, encode_clip_artifacts,
};
#[cfg(feature = "render-3d")]
pub use decal_atlas::{DecalAtlasRegistry, DecalSamplingMask};
#[cfg(feature = "render-3d")]
pub use deform::{DeformationDirtyTracker, LayerPlaybackCursor, PoseAnimator};
pub use device::{
    RenderDevice, device_descriptor, new_instance, resolve_window_physical_size,
    select_non_srgb_surface_format,
};
#[cfg(feature = "render-3d")]
pub use extract::SceneExtractor;
#[cfg(feature = "render-3d")]
pub use extract_effects::{MAX_GLOW_VERTICES, MAX_LIVE_PROBES, append_glow_vertices};
#[cfg(feature = "render-3d")]
pub use glb_loader::{GlbModelRegistry, GlbReloadEvent, LoadedGlbModel};
pub use hud_2d::{
    DEFAULT_HUD_FONT_TTF, Hud2dCompositor, adjust_hud_color_for_view,
    convert_screen_colors_srgb_to_linear, encode_overlay_on_encoder, hud_needs_cpu_srgb_to_linear,
};
pub use input::{InputMapper, rescale_deadzone, rescale_radial_deadzone};
#[cfg(feature = "render-3d")]
pub use lighting::{build_frame_input, graphics_settings_to_sgl};
#[cfg(feature = "render-3d")]
pub use materials::{
    DetailProjectionDef, MaterialVariantKey, MicroDetailDef, PbrMaterialDef, PbrMaterialRegistry,
    ProceduralFallbackKind, ResolvedMaterialInfo, WetnessDef, validate_and_fix_normal_map,
};
pub use offline_audio::{
    AudioTelemetry, OfflineAudioBouncer, OfflineAudioMixer, SAMPLE_RATE_HZ, SilentStretch,
    VoiceEventLog,
};
pub use origin::{FloatingOriginTracker, InterpolatedPose, PoseInterpolator};
#[cfg(feature = "render-3d")]
pub use primitives::BuiltinPrimitiveModels;
#[cfg(all(feature = "render-3d", target_arch = "wasm32"))]
pub use shaders::compile_scene_pipelines_slice;
#[cfg(feature = "render-3d")]
pub use shaders::{
    CompileStats, DEFAULT_WASM_COMPILE_JOBS_PER_FRAME, MAX_WASM_COMPILE_JOBS_PER_FRAME,
    MIN_WASM_COMPILE_JOBS_PER_FRAME, PipelinePrecompiler, PrecompileMode, PrecompileProgress,
    ShaderCompileDiagnostic, ShaderRegistry,
};
#[cfg(all(feature = "render-3d", not(target_arch = "wasm32")))]
pub use shaders::{CompileWorkerPool, compile_scene_pipelines};
pub use staging_ring::TripleStagingRing;
#[cfg(target_arch = "wasm32")]
pub use window::report_browser_fatal_error;
pub use window::{
    CursorGrabTarget, FrameCallback, PointerLockController, WindowConfig, WindowRunner, run_window,
};
