# ECS and Hot Reload

`mycelium-schema`, `mycelium-ecs`, and `mycelium-loader` own world state, component reflection, deterministic system execution, `cdylib`/`rlib` dual-linkage hot-reload, transactional panic recovery, 60-second rewind, and `<1 ms` world forks (`D-2`..`D-8`).

## Data Model & Memory Layout

### Entity Identifiers & Metadata
- **ECS-1 — Generational `EntityId`.** An `EntityId` is a non-zero `u64` packing a 32-bit slot index and a non-zero 32-bit generation (`NonZeroU64`). Despawned slots increment generation on reuse; stale `EntityId` lookups return `None` in `O(1)`.
- **ECS-2 — Built-in entity headers.** Every live entity carries an engine-owned header column: `parent: Option<EntityId>`, first-child / sibling intrusive links (for allocation-free deterministic hierarchy traversal), `flags: EntityFlags` (`VISIBLE`, `ENABLED`, `PERSISTENT`, `STATIC`), `name: SymbolId` (`SymbolId::EMPTY` when unnamed), and `lineage: LineageId` (`LineageId::DYNAMIC` when spawned imperatively without authored origin).
- **ECS-3 — Value-only `#[repr(C)]` components (`D-6`).** Every component registered by engine or `game-logic` must be `Copy + Send + Sync + 'static`, `#[repr(C)]`, with deterministic padding initialized to zero (enforced by `#[derive(Component)]`). Allowed field types (`FieldKind`):
  - Primitives: `bool`, `u8`, `u16`, `u32`, `u64`, `i8`, `i16`, `i32`, `i64`, `f32`, `f64` (`NaN` and `±Inf` rejected at validation boundaries and trapped in debug/dev assertions).
  - Math (`sgl_core::math` / `glam`): `Vec2`, `Vec3`, `Vec4`, `IVec2`, `IVec3`, `Quat`, `Mat4`, `ChunkCoord` (`IVec3`).
  - Handles: `Option<EntityId>`, `SymbolId` (interned immutable UTF-8 string in host `Arena`), `AssetId` (content-addressed or path-interned asset handle), `BlobId` / `TypedSlice<T>` (immutable CoW slice stored in host `Arena` pages).
  - Composites: fixed-size arrays `[T; N]`, nested `#[repr(C)]` `#[derive(SchemaValue)]` structs, and `#[repr(C, u32)]` tagged enums whose variants contain only `FieldKind` fields.
  - Raw pointers, references, `Box`, `Vec`, `String`, `Arc`, and trait objects inside components are compile-time errors in `#[derive(Component)]`.

### Schema Reflection
- **ECS-4 — `SchemaDescriptor`.** `#[derive(Component)]` generates a static `SchemaDescriptor`:
  - `slug: &'static str` (globally unique `lower_snake_case` identifier, e.g. `"health"`, `"transform3d"`),
  - `slug_hash: u64` (FNV-1a 64-bit hash of `slug`; collision checked at registration),
  - `layout_hash: [u8; 32]` (`BLAKE3` over field names, `FieldKind` tags, byte offsets, size, and alignment),
  - `size: u32`, `align: u32`, `flags: ComponentFlags` (`REPLICATED`, `PREDICTED`, `SPATIAL`, `TUNEABLE`),
  - `fields: &'static [FieldDescriptor]` (name, `FieldKind`, byte offset, default bytes, optional `TuneRange { min: f64, max: f64, step: f64, unit: &'static str }`),
  - `default_bytes: &'static [u8]` (canonical default value image).
- **ECS-5 — No Rust `TypeId` across boundaries.** Archetype lookup, query matching, serialization, network replication, and MCP inspection key components solely by `ComponentId` (dense `u16` assigned by the host from `slug` / `slug_hash`), never `std::any::TypeId` (which changes across `cdylib` compilations). Within a loaded `LogicModule`, `#[derive(Component)]` caches its resolved `ComponentId` in an `AtomicU16` slot initialized during module bind for `O(1)` zero-hash query access. The host validates the cached slot against the world’s component slug. Fresh and migrated worlds can assign different slots while running the same module concurrently.

### 64 KiB Copy-on-Write (CoW) Page Storage
- **ECS-6 — CoW archetype pages (`D-7`).** Every archetype table partitions entities into fixed **64 KiB aligned `Page` blocks** (`Arc<PageData>` with atomic refcount). Each page holds a contiguous SoA block of rows (`capacity = floor((65536 - header) / sum(component_sizes))`) plus a per-column dirty-tick stamp.
  - Reading a page dereferences `&PageData` directly with zero indirection beyond the page slice loop.
  - Writing a column on a page with `Arc::strong_count == 1` mutates in place with **zero allocation and zero copy**.
  - Writing a column on a shared page (`strong_count > 1`, i.e., retained by a snapshot, rewind keyframe, or active headless fork) allocates one 64 KiB page from the host's pooled page freelist, `memcpy`s the 64 KiB block (`~1–2 µs`), and mutates the private copy.
- **ECS-7 — Host `Arena` CoW.** Interned `SymbolId` tables are append-only per world lineage, and `BlobId` / `TypedSlice<T>` payloads reside in 64 KiB CoW arena pages under the same refcounted discipline, so snapshots and forks share variable-length strings/paths/inventories in `O(1)`.
- **ECS-8 — Snapshots, Rewind Ring, and `<1 ms` Forks.**
  - Taking a `WorldSnapshot` clones only the page-pointer table (`Vec<Arc<PageData>>`), entity slot directory pages, RNG cursor, tick counter, active event queue, and chunk delta headers — completing in **`<100 µs` for 100,000 entities**.
  - **Continuous Rewind Ring (`dev` builds).** Keep one minute of recorded input and periodic snapshots, with additional checkpoints for edits and changes in chunk residency. Retain matching spatial and steering state. Reconstruct into a separate inspection world. Where an operation bypasses recording, begin a new seekable interval at its end.
  - **`World::fork()`:** Clones any live or historical `WorldSnapshot` into an independent `SimWorld` instance (`Send`) in `<1 ms` for parallel headless simulation (`AGT-9`).
- **ECS-9 — Canonical `BLAKE3` World Digest.** `World::state_digest()` feeds tick, RNG cursor, sorted live `EntityId`s, and every authoritative component's declared field bytes (skipping padding bytes via `SchemaDescriptor`) into `sgl_core::StateHasher` (`CanonicalWrite`), yielding a platform-independent 32-byte `Digest` (`ARCH-5`).

## Deterministic System Execution & Causal Trace

- **ECS-10 — Fixed Step Schedule.** Each authoritative `SimWorld::step(inputs)` executes deterministic phases in strict order:
  1. Advance `tick += 1`; apply queued structural world/region/scene transitions.
  2. Ingest tick-stamped player `ActionState` edges and external commands.
  3. **`PreSim`** systems (timers, lifecycle hooks, AI sensor refresh).
  4. **`Gameplay`** systems (`game-logic` registered systems in explicit topological `before`/`after` declaration order; ties broken alphabetically by system `slug`).
  5. **`Physics`** systems (built-in 3D/2D `sgl-physics` movers, sweep contacts, trigger overlaps, and optional `rapier3d` step).
  6. **`PostSim`** systems (`game-logic` reaction handlers to `CollisionEvent` / `TriggerEvent`, hierarchy world-matrix & spatial broadphase cache refresh).
  7. Flush deferred `Commands` (`spawn`, `despawn`, `insert`, `remove`, typed `Event` buffers) deterministically at each phase barrier in ascending issuing `(system_index, thread_lane, sequence)` order.
  - In standalone play, sample the built-in `GameplayPause` at the tick boundary. While active only presentation systems run. Tick numbers and input history still advance for replay. Use gameplay elapsed time for game timers. Server and network client schedules ignore local pause requests (D-35).
- **ECS-11 — Typed Event Ring.** Gameplay events (`#[derive(Event)]`, `#[repr(C)]` Pod/Arena payloads) live in double-buffered typed ring queues (readable during the current and next phase, cleared after `PostSim`), capped by `max_events_per_step` (`65,536` default) so runaway event emitters drop and report a diagnostic rather than exhausting RAM.
- **ECS-12 — Causal Trace Ring (`dev` builds).** Records up to `8,192` recent structural commands, emitted gameplay events, panic reports, and sampled component-field mutations (`(tick, phase, system_slug, entity, component_slug, old_bytes, new_bytes)`), filterable by entity, component, event, or system via MCP (`AGT-5`). Zero overhead when disabled or in release builds.

## Dual-Linkage Rust Hot Reload & Crash Isolation

- **HOT-1 — `LogicVTable` C-ABI Contract (`D-3`).** `mycelium-api` defines a `#[repr(C)]` `LogicVTable`:
  - `abi_version: u32`, `rustc_version_hash: u64`, `engine_api_hash: [u8; 32]`,
  - `schemas: extern "C" fn() -> SliceRef<SchemaDescriptor>`,
  - `systems: extern "C" fn() -> SliceRef<SystemDescriptor>`,
  - `procgen_stages: extern "C" fn() -> SliceRef<ProcGenDescriptor>`,
  - `probes: extern "C" fn() -> SliceRef<ProbeDescriptor>`,
  - `bind_ids: extern "C" fn(*const HostBindTable)`.
  - `mycelium_api::export_game!(GamePlugin)` emits:
    - Under `#[cfg(feature = "hot-dylib")]`: the single exported C symbol `mycelium_logic_entry() -> *const LogicVTable` (inside a macro expansion that requires zero user `unsafe`, or via an auto-generated 10-line workspace `cdylib` wrapper crate so `game-logic` itself keeps `#![forbid(unsafe_code)]`).
    - Otherwise (release, server, `wasm32`, unit tests): a safe Rust constructor `pub fn logic_vtable() -> &'static LogicVTable` linked statically.
- **HOT-2 — Background Build & Epoch Swap.** When `mycelium-dev` detects changes under `crates/game-logic/` (or workspace logic subcrates):
  1. Runs `cargo build --profile dev-hot -p game-logic-dylib --message-format=json` asynchronously while the game continues running at full frame rate.
  2. On compiler error: leaves the currently loaded generation running untouched and publishes structured `file:line:column` diagnostics + `rustc` suggested fixes to `reload_status` and the Director status bar.
  3. On success: copies the output artifact to `.mycelium/hot/libgame_logic_gen<N>.<ext>` (unique path per generation so the OS dynamic loader never returns a stale cached image) and sends `HostMessage::SwapLogic { gen: N, path }` over the control channel.
- **HOT-3 — Tick-Boundary Schema Migration (`D-8`).** At the barrier before the next tick:
  1. Host loads `gen<N>`, verifies `abi_version`, `rustc_version_hash`, and `engine_api_hash` match the host's build (refusing incompatible binaries cleanly).
  2. For every `SchemaDescriptor`:
     - If `layout_hash` is unchanged: keep existing archetype pages untouched (`O(1)`, zero data movement).
     - If `slug` exists with a new `layout_hash`: rewrite affected archetype pages once using the **3-way field rule**:
       - Field present in old and new with identical `FieldKind`: copy live bytes if gameplay mutated it from old authored/default value; otherwise write new authored/default bytes.
       - Numeric widening (`i32 -> i64`, `f32 -> f64`, `Int -> Float`): convert losslessly; incompatible type change resets to new authored/default bytes and logs a migration notice.
       - Added field: initialize from prefab override if present on entity's `Lineage`, else `SchemaDescriptor` default.
       - Removed field: drop column bytes.
     - Newly declared component: register new `ComponentId`. Removed component still attached to live entities: detach column and log notice.
  3. Call `bind_ids` on `gen<N>`, swap active `LogicVTable`, and keep up to `4` retired dylib handles parked until no trace/backtrace references their instruction pointers before `dlclose`. Publish a candidate module and migrated world together only after successful migration. An outstanding native worker pins its own generation independently until it releases the detached simulation.
- **HOT-4 — Panic Rollback Transaction.** In `dev` builds, before `SimWorld::step`, the host takes a `<100 µs` CoW `pre_tick_snapshot`. Each `LogicVTable` system/generator/probe call runs inside `std::panic::catch_unwind`:
  - If a system panics: the host immediately restores `pre_tick_snapshot` (discarding partial mutations from that tick), records the panic message + resolved `file:line` backtrace against the faulting `system_slug`, marks that specific `system_slug` faulted-paused (or pauses simulation if configured) until the next `SwapLogic`, and **keeps the window, GPU renderer, and MCP connection alive**.
- **HOT-5 — Infinite-Loop Watchdog.** `mycelium-dev` monitors heartbeats during active ticks and headless forks. If a tick exceeds `watchdog_ms` (`500 ms` default in dev), `mycelium-dev` samples the wedged thread's native stack trace (`sample` on macOS / `backtrace` signal), terminates the wedged process, respawns it automatically from the last periodic CoW checkpoint stored in shared memory / `.mycelium/recovery.snap`, and reports the exact looping `file:line` to the agent.

## Acceptance

- Adding a field `armor: f32` (default `25.0`) to an existing `Health` struct and changing a movement system in `game-logic` hot-swaps into a running 10,000-entity world in `<450 ms`; all 10,000 entities keep their live `hp` and gain `armor == 25.0` (`ECS-6`, `HOT-2`, `HOT-3`).
- `World::fork()` on a 50,000-entity world completes in `<1 ms`, and mutating 100 entities in the fork copies only their touched 64 KiB pages (`ECS-6`, `ECS-8`).
- Scrubbing back 1,200 ticks in the 60-second rewind ring and stepping forward reproduces the exact 32-byte `BLAKE3` `state_digest()` of the original run (`ECS-8`, `ECS-9`).
- A deliberate `panic!("bad index")` inside a `Gameplay` system leaves the world at its exact pre-tick digest, keeps the window rendering at 60 FPS, reports `file:line` via MCP, and resumes cleanly once the fixed `cdylib` hot-swaps (`HOT-4`).
