# Rendering and Media

`mycelium-render` bridges the authoritative world to `sgl-3d`, `sgl-2d`, and `sgl-audio` (`0.16+`), managing floating-origin streaming, multi-view rendering (`PlayerView`, `DirectorView`, `AgentView`), stall-free GPU readback, spatial/offline audio, and deterministic MP4/WebM video capture (`D-13`..`D-15`, `D-20`, `D-21`, `D-24`).

## SGL3D & SGL2D Presentation Bridge

- **REN-1 — Shared `wgpu::Device` & Color-Space Contract.** Request one `wgpu::Device` via `sgl_3d::graphics_device::{limits, features, fsr_features}` (plus optional `ray_tracing_features` when `hardware_ray_tracing` is enabled, `TEXTURE_COMPRESSION_BC`, and `TIMESTAMP_QUERY`), using `sgl_webgpu::instance` on `wasm32`. Configure surfaces and 8-bit capture targets as non-sRGB (`Bgra8Unorm` / `Rgba8Unorm`) so SGL3D's exact sRGB transfer and dithering apply without Apple GPU shadow banding, and query `View::output_encodes_srgb()` when compositing `sgl-2d` HUD/UI on the same `CommandEncoder`.
- **REN-2 — Chunk-Aligned Floating Render Origin (`D-15`).** `mycelium-render` tracks `render_origin_chunk: ChunkCoord`. Whenever the primary view's camera moves more than `1` chunk (`32 m`) from `render_origin_chunk`, `mycelium-render` calls `sgl_3d::Scene::move_origin(delta_metres)` before applying frame edits. Every instance, light, decal, probe, fog volume, and camera pose submitted to `sgl-3d` is expressed relative to `render_origin_chunk`, preserving shadow caches, DDGI, and TAA motion history seamlessly.
- **REN-3 — Presentation Interpolation.** Between fixed simulation steps, moving entities (`!EntityFlags::STATIC`) interpolate `lerp(prev_pos, curr_pos, alpha)` and `slerp(prev_rot, curr_rot, alpha)` using `FixedClock`'s `alpha` (`1.0` while paused or single-stepping). Camera teleports/cuts set `FrameInput::camera_cut = true` for one finished frame.
- **REN-4 — Background Preparation & Frame Upload Budgets.**
  - Chunk meshes and procedural models are packed on worker threads via `sgl_3d::PreparedModel::new` / `with_shader_data` (`Send`, zero `wgpu` locks); streaming GI cells pack via `PreparedIrradianceRegion`.
  - Main-thread admission into `sgl_3d::Scene` (`add_model`, `set_model`, `write_irradiance_cells`) is strictly throttled to configurable per-frame budgets (default `max_chunk_uploads_per_frame = 16`, `max_upload_bytes_per_frame = 8 MiB`), nearest-to-camera first.
- **REN-5 — Mobility & TAA Footprint Discipline (`D-20`).**
  - Entities with `EntityFlags::STATIC` register as `sgl_3d::Mobility::Static` and are never passed to `Scene::set_instance` unless edited or hot-reloaded.
  - Moving actors/projectiles register as `sgl_3d::Mobility::Moving`; `mycelium-render` calls `Scene::set_instance` **only** for moving instances whose interpolated pose, visibility, or material override changed since the last rendered frame.
  - Bulk chunk streaming admissions within a single frame respect SGL3D's non-motion footprint threshold (`<1,024` static draw edits / `<2^21` triangles per frame) to avoid unnecessary full-view TAA history rearms.
- **REN-6 — Dirty-Checked Deformation & Secondary Motion (`D-20`).** Skeletal clips (`AnimationGraph3d`) sample `sgl_3d::animation::Pose` and step `sgl_3d::spring_bones::SpringBones` on the CPU without steady-state allocation. `Scene::set_instance_deformation` is called **only** when an entity's joint matrices or morph weights changed (or while visible and actively animating), preventing redundant GPU compute skinning, local-shadow invalidations, and hardware RT BLAS rebuilds on idle rigs.
- **REN-7 — Lighting, Cascaded DDGI, & Probes.**
  - Up to 4 `DynamicGiVolume` cascades automatically recenter (probe-grid snapped) around the primary camera unless overridden by a fixed room volume.
  - `LiveSpecularProbe` entities default to `ProbeRefreshPace` budgeted face-per-frame updates and refresh only when moving/edited content enters their influence bounds.
  - Decal textures (`DecalImageId`) pre-register at scene/asset load so runtime decal placement never triggers mid-combat decal-atlas repacks.
- **REN-8 — Hitch-Free Pipeline Precompilation.** On startup, scene/region transitions, graphics setting changes, or new material/shader reloads, `mycelium-render` runs `sgl_3d::Renderer::compile` planning passes and dispatches `CompileJob`s across the background worker pool (native) or paced WebGPU async pipeline creation (`8..16` jobs/frame on `wasm32`) before first presentation where a loading transition is active, and asynchronously in the background during live dev hot-adds.
- **REN-9 — Live Validated WGSL Shaders.** `shaders/*.wgsl` files map to `sgl_3d::Scene::add_shader` (programmable vertex/surface shaders with typed uniform blocks, per-instance `vec4<f32>`, and per-vertex `vec4<f32>`) and `Scene::add_hdr_effect` (linear HDR full-screen effects). Edits to `.wgsl` files validate against SGL3D's `SHADER_LOOP_BUDGET = 256` (`AR-12`); a failing edit leaves the previous shader active and reports exact WGSL line/column errors via MCP.
- **REN-10 — Zero Steady-State Render Extraction (`ARCH-4`).** `mycelium-render` retains entity-to-`InstanceId`/`LightId`/`DecalId` dense slot maps and reusable scratch vectors; steady-state frames allocate zero heap bytes.

## Multi-View Agent Camera & Stall-Free GPU Readback Ring

- **REN-11 — Single-Pass Multi-View Rendering (`D-13`).** `mycelium-render` drives one `sgl_3d::Renderer::render(&device, &queue, &mut encoder, &mut scene, &mut view_frames)` call per frame containing:
  1. **Primary View (`views[0]`):** `PlayerView` during normal play, or `DirectorView` while the human is in God Mode (steering DDGI cascades, primary LODs, and audio listener unless locked to avatar).
  2. **Secondary Views (`views[1..]`):** Active `AgentView`s (offscreen virtual cameras controlled by MCP tools, plus optional in-world `ViewOutput::RenderTexture` monitors).
  - Inactive `AgentView`s are omitted from `view_frames` and configured with `Antialiasing::Smaa` (or `Off` during geometric audits) and `ShadowQuality::Low` by default so intermittent single-shot agent captures require no multi-frame temporal warmup and keep VRAM bounded (allocated lazily on first agent visual call, released after configurable idle timeout).
- **REN-12 — Auxiliary `SourceId` & Linear Depth Targets.** `DirectorView` (when picking is active) and `AgentView`s enable the lightweight per-view `(instance_id, primitive_id)` (`Rg32Uint`) and linear depth (`R32Float`) outputs (and world normal `Rgba16Float` when requested by `observe_view`), mapped back through `mycelium-render`'s `InstanceId -> (EntityId, LineageId)` table.
- **CAP-1 — Persistent Triple-Buffered `MAP_READ` Staging Ring (`D-14`).** `mycelium-render` maintains a pool of 3 pre-allocated `wgpu::Buffer` (`MAP_READ | COPY_DST`, row-pitch padded to `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT = 256`) slots per active capture stream:
  - Frame $N$: encodes `copy_texture_to_buffer` on the main frame encoder before `queue.submit`.
  - Frame $N+1 / N+2$: polls non-blockingly (`map_async` callback), reads mapped bytes without stalling the GPU pipeline, unmaps, and recycles the slot.
  - Synchronous immediate capture is used only in headless single-frame CLI/fork renders where no interactive window is pacing at 60–120 Hz.
- **CAP-2 — Annotated Semantic Overlay Pass.** When `observe_view` requests `annotated: true`, `mycelium-render` renders a clean offscreen `sgl-2d` overlay pass onto a copy of the `AgentView` RGB target, drawing:
  - Screen-projected 3D AABB wireframes and `@<EntityId>` high-contrast pill badges (occluded entities culled against the `SourceId`/depth buffer so hidden actors behind walls do not clutter the image),
  - World-space 1 m / 10 m ground grid ticks, cardinal `+X/+Y/+Z` compass, velocity vectors, active `@pin`/`@zone` markers, and optional NavMesh polygon outlines.
- **CAP-3 — Multi-Angle Inspection Presets.** `observe_view` supports single-call composite sheets rendered across 4 temporary/cycled sub-views into one contact-sheet PNG: `turntable_4` (front/right/back/iso around an entity or `@pin`), `ortho_top_map` (orthographic top-down map with metric scale bar over a chunk/region), and `before_after` diff composites.

## Audio Playback, Offline PCM Bounce, & Deterministic Video Clips

- **CAP-4 — Live Spatial Audio.** `mycelium-render` drives `sgl_audio::AudioEngine` (`rodio` on native, Web Audio on `wasm32`), syncing `AudioListener3d` (primary view or avatar) and `AudioEmitter3d` / one-shot cues using chunk-relative positions.
- **CAP-5 — Deterministic Offline PCM Bounce & Audio Telemetry (`D-24`).** Headless forks and `capture_clip` run `sgl-audio`'s offline PCM mixer at fixed `48_000 Hz` (`samples_per_tick = 48_000 / tick_hz`), mixing every active emitter and one-shot cue via `sgl_audio::spatialize` into an interleaved stereo `f32` buffer and computing an `AudioTelemetry` JSON report:
  - `peak_dbfs`, `integrated_rms_dbfs`, `stereo_balance` (`-1.0..=1.0`),
  - `clipping_samples` (`|s| > 1.0`), `silent_stretches` (`< -60 dBFS` exceeding `0.25 s`),
  - `voice_events`: timestamped log of clip starts/stops, final `(left_gain, right_gain)` spatial pan, and an automatic `spam_warning` flag when identical clips re-trigger `> 8` times within `200 ms` ("machine-gun sound bug").
- **CAP-6 — Deterministic Fixed-`dt` Video Capture (`capture_clip`).**
  - Steps a live or forked world across `ticks` at exact `1 / tick_hz` virtual steps, capturing offscreen `AgentView` frames via the staging ring at `fps` (`30` or `60`) regardless of whether wall-clock rendering runs 5× faster or 3× slower than real time.
  - Pipes raw `Rgba8` frames + offline `48 kHz` PCM audio to hardware-accelerated H.264/AAC `.mp4` (macOS `VideoToolbox` / `ffmpeg` subprocess pipe; WebCodecs / WebM in browser) into `.mycelium/captures/<id>.mp4`, accompanied by a `4×N` timestamped keyframe filmstrip `.png` and synchronized tick/FPS/GPU-pass/audio telemetry JSON.

## Acceptance

- Crossing 100 chunk boundaries (`3.2 km`) in a lit shadowed 3D scene triggers `Scene::move_origin` without a single shadow-map flash, DDGI reset, or TAA smear (`REN-2`).
- Capturing 180 frames (`3.0 s` @ 60 FPS) from `AgentView` while `PlayerView` runs in a window drops zero frames on `PlayerView` (no synchronous `device.poll` stall) and leaves `PlayerView`'s camera pose and TAA history untouched (`REN-11`, `CAP-1`).
- `observe_view(annotated: true)` draws `@<EntityId>` badges only on visible unoccluded entities, and `pick_pixel(x, y)` returns the exact `EntityId`, world coordinate, surface normal, and source `Lineage` of a vertex-shader-bent tree (`REN-12`, `CAP-2`).
- `capture_clip` on a headless forked world produces a frame-accurate `.mp4` with synchronized stereo spatial audio, a keyframe filmstrip `.png`, and an `AudioTelemetry` report that flags an injected 60 Hz duplicate footstep bug (`CAP-5`, `CAP-6`).
