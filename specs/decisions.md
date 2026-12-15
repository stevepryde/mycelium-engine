# Decisions

Durable architectural decisions for Mycelium Engine (clean-slate 2026 architecture) and why. Keep identifiers stable; supersede a decision with a new entry rather than rewriting history.

- **D-1** Games and engine systems are 100% Rust, RON data, and WGSL shaders. There is no embedded scripting language (Nybl is dropped).
  *Why:* Frontier AI agents write markedly better, faster-verified code in statically typed Rust (`rustc` catches cross-cutting refactors across 100k+ LoC in `<0.5 s` with zero syntax hallucination), and native SoA Rust eliminates the `~2 µs/entity` single-threaded scripting bottleneck.
- **D-2** All persistent world state is owned by the long-lived engine host process; gameplay code (`game-logic`) is stateless systems, procedural generators, and schema declarations.
  *Why:* Hot-reloading code, deterministic snapshots, `<1 ms` world forks, 60-second rewind, and network replication all require the engine host to own and inspect every byte of game state while code is swapped underneath.
- **D-3** Dual-linkage gameplay crate: in native development (`dev-hot`), `game-logic` compiles as a thin `cdylib` swapped atomically between ticks; in release and browser builds (`native`, `macos-app`, `server`, `web`), the exact same `game-logic` crate links statically as a standard Rust `rlib`.
  *Why:* Gives sub-500 ms live code reload while the 3D window stays running in development, with zero ABI overhead, zero `dlopen`, and full LTO on native, headless server, and `wasm32-unknown-unknown` targets.
- **D-4** `#![forbid(unsafe_code)]` is enforced across every game crate and every engine crate except two isolated native operations. The first is the dynamic-library loader shim (`mycelium-loader`, compiled only under `#[cfg(all(feature = "dev-hot", not(target_arch = "wasm32")))]`).
  The second is the native 3D device request in `mycelium-render`. Accept wgpu’s experimental feature contract only for SGL’s adapter-supported ray query. Report any implementation safety bugs to wgpu.
  *Why:* The native host owns dynamic loading and GPU feature negotiation. Games can use hardware traversal without unsafe game code.
- **D-5** `game-logic` is forbidden from linking heavy host dependencies (`wgpu`, `sgl-3d`, `sgl-2d`, `sgl-audio` playback backends, `winit`, `tokio`). It depends only on `mycelium-api`, `sgl-core`, and `sgl-physics`.
  *Why:* Keeps incremental compilation and `cdylib` linking under `~200–450 ms` on Apple Silicon even as a game scales past 100k LoC.
- **D-6** ECS components are `#[repr(C)]` Pod/value types composed of scalars, `glam` math types, fixed arrays, enums, `EntityId`, `AssetId`, and host-owned arena handles (`SymbolId`, `BlobId`, `SliceId`) — never dylib-allocated `Box`, `Vec`, or `String` pointers.
  *Why:* Prevents cross-allocator drops across `cdylib` reloads and makes archetype pages trivially `memcpy`-clonable, Copy-on-Write snapshotable, and canonically hashable (`BLAKE3`).
- **D-7** Columnar archetype storage backed by fixed 64 KiB Copy-on-Write (CoW) memory pages.
  *Why:* Enables dense SIMD/cache-friendly system iteration alongside `<1 ms` headless world forks, zero-cost `std::panic::catch_unwind` tick rollback, and a continuous 60-second in-RAM rewind ring buffer.
- **D-8** Three-way field preservation on live schema and prefab reloads: fields still equal to their previous authored value update to the new authored value; fields mutated by gameplay retain their live value if name and type remain compatible; added fields take defaults.
  *Why:* Editing a prefab's scale, tint, or tuning constant updates live actors immediately without wiping played positions, health, or scores.
- **D-9** An out-of-process dev host (`mycelium-dev`) is the project's single immortal MCP endpoint; game processes (`standalone`, `server`, `client`, `web` browser tabs) connect *out* to it over loopback WebSocket.
  The game's pinned shell owns a background session per checkout. The CLI discovers it from subdirectories and reuses supervised windows. Session control and launch credentials are local and ephemeral.
  Keep the reusable agent skill in the engine. Generate a self-contained, refreshable section of each game's agent guide so updates preserve project instructions and work without a global installation.
  *Why:* The agent's MCP connection survives game rebuilds, panics, hangs, multi-process multiplayer restarts, and browser reloads.
- **D-10** Repository files (`.rs`, `.ron`, `.wgsl`, `world.annotations.json`, source assets) are the sole durable source of truth. Runtime mutations (MCP patches, `#[tune]` slider scrubs, spawned test entities) are ephemeral until explicitly committed back to files.
  *Why:* Keeps the entire game deterministic, reviewable, and diffable in Git with no hidden binary editor state.
- **D-11** No traditional human scene editor. Instead, `feature = "dev"` compiles a minimal in-game **Director Mode** overlay (`sgl_2d::ui` + `sgl_2d::Overlay` + `sgl_3d` outlines), stripped completely from release exports.
  *Why:* AI agents and procedural generators do the authoring; the human only needs high-bandwidth spatial pointing, time scrubbing, and feel-tuning sliders inside the live game.
- **D-12** Spatial Deixis (`@pin` and `@zone` anchors) with automatic `Lineage` tracking (`Prefab`, `RegionStamp`, or `ProcGen` rule + file/span). Click selects the preview. Save or send creates an anchor. Humans and agents share project notes and rules, committed alongside code. Only explicit human submissions initiate agent work. The dev host sends one instruction at a time per connected thread. The agent may delegate parts of that instruction while later requests wait.
  Show thread availability and queue progress in Director. Only explicit submissions enter the per-thread queue. Retry pre-delivery outages while the host lives and require confirmation for uncertain delivery.
  *Why:* Lets the human fly anywhere in God Mode, click an object or drag a 3D volume, and tell the agent *"look at `@1` / build a bridge across `@zone_1`"*, giving the agent exact coordinates, surface normals, entity state, and the source file responsible.
- **D-13** Multi-view single-pass agent perception: `mycelium-render` maintains an independent virtual camera (`AgentView`) rendered alongside `PlayerView`/`DirectorView` in a single `sgl_3d::Renderer::render` submission.
  *Why:* SGL3D shares scene prep, skinning, BLAS/TLAS, and DDGI across views in one `render` call; the agent can freely inspect and audit distant or angled views without hijacking the human's camera or pausing play.
- **D-14** Persistent triple-buffered `MAP_READ` staging ring for GPU captures (RGB, Annotated `@id` Overlay, Linear Depth, World Normal, and `SourceId` entity/primitive IDs).
  *Why:* Avoids per-capture buffer allocation and synchronous `device.poll` pipeline stalls during video recording and multi-angle agent visual inspection.
- **D-15** Authoritative world coordinates use `(ChunkCoord: IVec3, LocalPos: Vec3)` (`32 m` default chunk edge) with `DVec3` helpers, driving automatic chunk-aligned `sgl_3d::Scene::move_origin` and chunk-local `sgl-physics` queries.
  *Why:* Eliminates `f32` rendering jitter and preserves `sgl-physics` `MoverSettings::skin` ULP precision across multi-kilometre open worlds without resetting SGL3D shadow caches or TAA history.
- **D-16** Chunk content evaluates as a deterministic three-layer stack: `Layer 0 (Rust ProcGen)` ⊕ `Layer 1 (Spatial Region Modifiers/Splines/Stamps in .region.ron)` ⊕ `Layer 2 (Persistent Dynamic Entities)`.
  *Why:* Scales to large procedural worlds without 200k-line hand-placed scene files while allowing localized non-destructive edits that hot-remesh only affected chunks on worker threads.
- **D-17** Static mesh/terrain collision is partitioned per chunk (`sgl_physics::TriangleSet` or `HeightField` per chunk + chunk-indexed `ColliderSet` broadphase for authored solids), composing only overlapping chunks per query.
  *Why:* Respects `sgl-physics`'s immutable `TriangleSet` design and hard `MAX_QUERY_TRIANGLES = 4,096` / `MAX_QUERY_CELLS = 4,096` caps (`Unanswered` prevention) while keeping chunk remeshing `O(1)` in world size.
- **D-18** `sgl-physics` kinematic simulation (`move_and_slide`, `MoverState`) is the built-in 3D/2D movement foundation; `rapier3d` (`enhanced-determinism`) is an optional `physics-rigid` Cargo feature.
  *Why:* Matches SGL's physics philosophy — deterministic, cheap, easily predicted character/arcade movement by default, rigid-body solver cost only for games built around stacking, joints, or ragdolls.
- **D-19** Built-in off-thread tiled NavMesh generation (derived directly from each chunk's walkable `sgl-physics` geometry and `MoverConfig` capsule metrics), hierarchical pathfinding (HPA\*), and crowd steering.
  *Why:* Agents and NPCs need out-of-the-box 3D navigation, reachability auditing, and closed-loop `move_to` tactical control on any procedural or imported geometry.
- **D-20** World architecture and props default to `sgl_3d::Mobility::Static`; skeletal `Pose` and `SpringBones` updates are dirty-checked before calling `Scene::set_instance_deformation`.
  *Why:* Preserves SGL3D's static local-shadow face caching, static QBVH, and hardware BLAS reuse, and avoids exceeding SGL3D's 1,024-draw non-motion TAA footprint cap.
- **D-21** Zero steady-state per-frame and per-tick heap allocations or GPU resource creations on simulation and rendering hot paths.
  *Why:* Extends SGL's `AR-14` zero-allocation discipline up through ECS iteration, transform propagation, spatial queries, and render extraction for locked frame pacing.
- **D-22** Unified simulation across `standalone`, `server`, and `client` roles using `sgl_core::prediction::Predictor` for local client prediction, `SnapshotBuffer::insert_recent` for remote interpolation, and chunk-based Area-of-Interest (AOI) quantized delta baselines over `sgl-net`.
  *Why:* Scales beyond `sgl-net`'s 1,168-byte single-datagram `LatestState` limit (~24 players) to large multiplayer worlds with responsive zero-lag local movement.
- **D-23** Inspection and tape playback never rewind the live game. Test forks are temporary, isolated and discarded without write-back. Three-layer autonomous agent playtesting stack: (1) zero-compile JSON Tactical Goal & Watchpoint sequences over MCP (`move_to`, `look_at`, `tap`, `stop_on`), (2) hot-loaded Rust bot/probe functions in `game-logic` (~300 ms compile), and (3) deterministic `.tape.ron` input/digest replay files.
  *Why:* Solves LLM round-trip latency (1–3 s) during 60 Hz 3D gameplay while turning every reproduced bug into a `<50 ms` headless regression test.
- **D-24** Deterministic offline fixed-`dt` video + audio clip capture (`capture_clip`) producing synced MP4/WebM, a keyframe contact-sheet PNG, an offline `sgl-audio` PCM mix, and a structured audio telemetry digest.
  *Why:* Lets multimodal agents see motion/animation defects and verify audio timing, spatial panning, silence, clipping, and voice spam deterministically faster than real time.
- **D-25** Native desktop (`dev-hot`) is the primary authoring loop; browser (`wasm32-unknown-unknown` + `sgl-webgpu`) is a first-class verification and release target supporting live `.ron`/`.wgsl` reload over the control channel.
  *Why:* Native `cdylib` hot-swap + multi-core worker pools maximize AI iteration speed while keeping SGL's native/browser parity intact.
- **D-26** Never fork or vendor patched SGL crates. Reusable low-level gaps (`View` lightweight ID/depth readback target outside `diagnostics`, `sgl-audio` offline PCM mixer tap, `sgl-physics` `HeightField` active-edge seam smoothing) land upstream in `~/projects/sgl`.
  *Why:* Preserves a single clean boundary between reusable SGL primitives and Mycelium's engine/world/agent runtime.
- **D-27** One repository per game, linking `mycelium-engine` (facade crate) and matching `sgl-*` versions via `Cargo.lock`, managed by the `myce` CLI.
  *Why:* Each game pins its exact engine revision, strips `dev` machinery cleanly on export, and avoids collisions with the `mycelium` crate name on crates.io.
- **D-28** Automated asset ingestion daemon in `mycelium-dev` compiles raw source assets (`assets/`) into content-addressed cached runtime artifacts (validated green-up normals, MikkTSpace tangents, meshopt + LODs, KTX2 BC7/ASTC, PMREM, collision hulls) and packs `game.bundle` + combined third-party licence notices on export.
  *Why:* Agents drop raw generated `.glb`/`.png`/`.wav` assets into `assets/` and get optimal GPU/streaming formats and hot-swaps automatically without manual GUI asset steps.

- **D-29** SGL3D removed baked diffuse lighting. Use live scene lights and runtime GI. Omit the baked-light flags and lightmap vertex data. Reflection probes remain independent. Rebuild the host and game logic together after the component schema change.

- **D-30** Preserve rectangular light dimensions and per-instance GI emission from the game. Keep live reflection capture bounded to one refresh step per frame. Games request recapture when partitions move or room lights switch. The renderer refreshes all active probes when shared lighting changes and waits for SGL to finish filtering the sky. Rebuild the host and game logic together for the new component schemas.

- **D-31** Use bounded native workers for agent experiments. Transfer isolated state at a tick boundary, keep offscreen rendering and media encoding with the experiment, and retain the matching game module until its work exits. A reload or disconnect invalidates the session's forks without joining workers on the window thread. This keeps long simulations and GPU readbacks out of the frame loop.

- **D-32** Keep full-screen scene effects local to presentation. The game selects a WGSL asset and a four-float parameter block. The renderer resolves it against the current shader registry each frame so hot reload, the startup loading gate and game-view captures share the same SGL effect. Rebuild the game and host together for the new built-in component.

- **D-33** Let games request the existing window loading gate for scene changes. The game draws its loading HUD and schedules entry actions on the following tick. The host waits between ticks, keeping render timing out of snapshots, replays and headless simulation. Rebuild host and game together for the new WorldHost method.

- **D-34** Keep GLB surface shader selection on `Mesh3d`. SGL assigns shaders to materials shared by a model, so each model and shader pair gets its own upload. Instances sharing that pair vary their four shader values independently. WGSL reload replaces the shader on the existing materials.

- **D-35** A standalone game can pause gameplay from its own menu. Keep stepping input and presentation so the menu can resume, restart or change scenes. Freeze navigation, movers, game systems, live audio and the render clock. The Director's separate pause still stops the entire scheduler. Rebuild host and game together for the new built-in component.

- **D-36** The native window owns audio output recovery. An unavailable device at launch is temporary. Keep simulation and presentation responsive while the host retries SGL output. Device choice follows the system. A deliberately headless renderer stays headless.
