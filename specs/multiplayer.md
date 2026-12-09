# Multiplayer

Mycelium runs one deterministic Rust gameplay simulation across three process roles — `standalone`, `server`, and `client` — built on `sgl-net` transports and `sgl_core::prediction` (`D-22`). Solo games and large multiplayer games share the exact same ECS components, `sgl-physics` movers, and chunked world model.

| Role | World Authority | Local Prediction | Presentation & Audio | Networking |
| --- | --- | --- | --- | --- |
| `standalone` | Yes | Not needed (0 ms local) | Yes | None |
| `server` | Yes | No | No (headless, zero `wgpu`/`winit`) | Listens (UDP + WebSocket mux) |
| `client` | No | Yes (`PREDICTED` components) | Yes | Connects (UDP native, WebSocket web/native) |

## Requirements

- **NET-1 — Single Gameplay Codebase.** Systems in `game-logic` declare their execution domain (`SystemDomain::Authority` [default], `SystemDomain::Predicted` [runs on `standalone`, `server`, AND inside client `Predictor` step/replay], or `SystemDomain::Presentation` [runs on `standalone` and `client` only]). Gameplay code never writes raw sockets or packet framing.
- **NET-2 — Shared Transports (`sgl-net`).** A dedicated `server` listens on one port for both native UDP (`ThreadedUdpServer` / polled `ServerIo` with `/24` & `/64` cookie handshake) and WebSocket (`ServerIoMux`), so native desktop clients and browser WASM clients share the same session. Automated multiplayer tests run deterministically over `sgl_net::memory_duplex` and seeded `SimulatedNetwork` (configurable latency, jitter, packet loss, reordering) with caller-supplied virtual `now_ms`.
- **NET-3 — Protocol & Schema Handshake.** On connect, `ClientHello` sends the engine wire protocol version, `content_manifest_hash`, and combined `SchemaDescriptor` replication digest. A mismatch returns `ServerRefused { reason }` cleanly; in `dev` mode, a client whose hot-reload lands a frame ahead/behind the server automatically retries and rejoins once both reach the same generation.
- **NET-4 — Client-Sends-Intent-Only.** Clients never transmit entity or component state. After `ClientHello`, a client transmits only:
  1. Tick-stamped `PlayerInputFrame`s (declared digital/analog action states + quantized aim/look orientation where declared) over `sgl-net` `Unreliable(Lane::Inputs)`, redundantly bundling the latest unacknowledged ticks,
  2. Declared `#[derive(ClientIntent)]` RPC commands (e.g. inventory equip, dialogue choice, build request) over `Reliable(Lane::Control)`, validated by `Authority` systems on the server.
- **NET-5 — Local Client Prediction & Reconciliation (`sgl_core::prediction`).**
  - The server buffers each player's incoming frames in `sgl_core::prediction::InputQueue` (repeating last input on transient gap, dropping late duplicates, exposing `skip_to` on severe stall).
  - The client steps its owned avatar entity (and any attached `ComponentFlags::PREDICTED` components, notably `WorldTransform3d` and `Mover3d`) immediately each local tick through `sgl_core::prediction::Predictor` using the exact same `SystemDomain::Predicted` Rust movement functions and chunk-local `sgl-physics` world as the server (`PHYS-1`).
  - When an authoritative baseline arrives for tick $T$, `Predictor::reconcile` compares predicted vs. server state (and optional `CanonicalWrite` digest), replays pending inputs $T+1..=\text{now}$ on mismatch, and feeds visual offset smoothing into `sgl_core::prediction::Correction` so minor reconciliations never pop the camera.
- **NET-6 — Remote Entity Interpolation (`SnapshotBuffer`).** Non-predicted replicated entities on a client buffer incoming server states in `sgl_core::prediction::SnapshotBuffer` (`insert_recent` / `sample_with`), rendering smoothly `interp_delay_ticks` (default `2..3` ticks) behind server arrival with bounded velocity extrapolation (`max_extrapolate_ticks = 4`).
- **NET-7 — Chunk Area-of-Interest (AOI) Interest Management (`D-22`).**
  - Rather than replicating the entire world in one flat snapshot (which breaks `sgl-net`'s `MAX_LATEST_STATE_BYTES = 1,168` and 4 MiB bounds in large worlds), the server tracks each connected player's `interest_chunks` (chunks within `net_aoi_radius` of that player's anchor, plus global persistent session entities).
  - Entities entering a player's AOI transmit a spawn + full replicated component baseline on `Reliable(Lane::WorldState)`; entities leaving AOI transmit an AOI-exit notice.
- **NET-8 — Quantized Delta Baselines & Lane Priority.**
  - Steady-state per-tick updates for `ComponentFlags::REPLICATED` components within a client's AOI encode against the last client-acknowledged baseline tick using postcard + field quantization (`LocalPos` 16-bit/20-bit sub-millimetre within `32 m` chunk, `Quat` smallest-three 32/48-bit).
  - High-priority nearby movers pack into unfragmented `Unreliable` / `LatestState` datagrams (`<= 1,168 B`), falling back across prioritized entities per tick (starvation-ordered priority accumulator) so dense crowds degrade update rate gracefully for distant actors rather than stalling reliable TCP-like queues.
  - Reliable chunk terrain/entity deltas (`Layer 2` dynamic edits), lifecycle spawns/despawns, and gameplay events share `sgl-net`'s 4 weighted DRR `Reliable` lanes (`Control`, `Lifecycle`, `WorldState`, `BulkAssetsOrChunks`) so large chunk transfers never head-of-line block player spawns or intents.
- **NET-9 — Client-Local Presentation Entities.** `SystemDomain::Presentation` systems on a client may freely spawn, mutate, and despawn local-only entities (VFX particles, shell casings, ragdoll proxies, UI widgets, camera rigs) in a reserved local `EntityId` namespace bit that never collides with server-replicated `EntityId`s; attempting to mutate a server-owned `REPLICATED` component from a `Presentation` system is rejected at compile time (via query wrapper) or trapped in `standalone` and `client` alike.
- **NET-10 — Multi-Process Live Reload.** Under `mycelium-dev`, running `1 server + N clients` on one machine hot-swaps `game-logic` `cdylib` and `.ron` patches into every running process; self-describing schema hashes (`NET-3`) handle transient 1-tick skew across processes cleanly without crashing any peer.

## Acceptance

- A movement/platforming game authored and tested in `standalone` runs unchanged across `1 server + 2 native UDP clients + 1 browser WebSocket client` (`NET-1`, `NET-2`).
- Under `SimulatedNetwork` with `80 ms` RTT and `2%` packet loss, a client walking across chunk boundaries and up stairs via `Predictor` matches server `MoverState` with zero permanent divergence (`digest_of` match on quiet frames) and smooth remote player interpolation (`NET-5`, `NET-6`).
- A server world holding `50,000` entities across `400` chunks with `64` simulated players stays under per-client bandwidth budgets by replicating only each player's `interest_chunks` AOI (`NET-7`, `NET-8`).
