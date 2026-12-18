//! Dual-linkage `LogicVTable`, `LogicModuleHeader`, system descriptors, procedural chunk
//! generation contracts, playtest probe hooks, and zero-allocation `SystemCtx` (`HOT-1`, `ECS-10`, `PG-1`).

use bytemuck::Pod;
use glam::{Quat, Vec3};
use mycelium_schema::{
    AssetId, BlobId, ChunkCoord, ComponentId, EntityFlags, EntityId, LineageId, SchemaDescriptor,
    SymbolId, fnv1a_64,
};
use serde::{Deserialize, Serialize};
use sgl_core::SplitMix64;

use crate::input::PlayerAim;
use crate::spatial::{ChunkVisualMesh, GroundHit3d, OverlapHit3d, SphereCastHit3d, WorldPos3d};

/// Magic word `"MYCELOGI"` identifying a valid Mycelium `LogicModuleHeader` (`HOT-1`).
pub const LOGIC_MODULE_MAGIC: u64 = 0x4D59_4345_4C4F_4749;
/// Current binary ABI version of `LogicModuleHeader` + `LogicVTable`.
pub const LOGIC_ABI_VERSION: u32 = 2;

/// Exact `rustc --version --verbose` FNV-1a 64-bit hash baked when compiling `mycelium-api`.
pub const fn rustc_version_hash() -> u64 {
    parse_u64_const(env!("MYCELIUM_RUSTC_VERSION_HASH"))
}

/// Engine API contract hash ensuring host and hot-loaded `cdylib` share identical `mycelium-api` definitions.
/// Automatically computed at build time from `CARGO_PKG_VERSION` and every `mycelium-api/src/**/*.rs` file
/// so any change to `WorldHost`, `LogicVTable`, or API types rejects stale hot-reload dylibs.
pub const fn engine_api_hash() -> [u8; 32] {
    parse_hex_32_const(env!("MYCELIUM_ENGINE_API_HASH"))
}

const fn hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

const fn parse_hex_32_const(s: &str) -> [u8; 32] {
    let bytes = s.as_bytes();
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 && (i * 2 + 1) < bytes.len() {
        out[i] = (hex_nibble(bytes[i * 2]) << 4) | hex_nibble(bytes[i * 2 + 1]);
        i += 1;
    }
    out
}

const fn parse_u64_const(s: &str) -> u64 {
    let bytes = s.as_bytes();
    let mut val = 0u64;
    let mut i = 0;
    while i < bytes.len() {
        let d = (bytes[i] - b'0') as u64;
        val = val * 10 + d;
        i += 1;
    }
    val
}

/// Strict `#[repr(C)]` 48-byte C-ABI handshake header checked by `mycelium-loader`
/// *before* dereferencing any Rust `&'static LogicVTable` symbol (`HOT-1`, `HOT-3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct LogicModuleHeader {
    pub magic: u64,
    pub abi_version: u32,
    pub reserved: u32,
    pub rustc_version_hash: u64,
    pub engine_api_hash: [u8; 32],
}

impl LogicModuleHeader {
    #[must_use]
    pub const fn current() -> Self {
        Self {
            magic: LOGIC_MODULE_MAGIC,
            abi_version: LOGIC_ABI_VERSION,
            reserved: 0,
            rustc_version_hash: rustc_version_hash(),
            engine_api_hash: engine_api_hash(),
        }
    }

    /// Validate a candidate module header against the host's expected header.
    pub fn verify_compatible(&self, host: &Self) -> Result<(), String> {
        if self.magic != LOGIC_MODULE_MAGIC {
            return Err(format!(
                "invalid logic module magic: expected {LOGIC_MODULE_MAGIC:#x}, got {:#x}",
                self.magic
            ));
        }
        if self.abi_version != host.abi_version {
            return Err(format!(
                "ABI version mismatch: host={}, dylib={}",
                host.abi_version, self.abi_version
            ));
        }
        if self.rustc_version_hash != host.rustc_version_hash {
            return Err(format!(
                "rustc compiler version mismatch: host={:#x}, dylib={:#x}",
                host.rustc_version_hash, self.rustc_version_hash
            ));
        }
        if self.engine_api_hash != host.engine_api_hash {
            return Err("engine_api_hash mismatch; rebuild host and game-logic together".into());
        }
        Ok(())
    }
}

/// Trait implemented by `#[derive(Component)]` (`ECS-3`, `ECS-4`, `ECS-5`).
pub trait Component: Copy + Send + Sync + Default + 'static {
    const SCHEMA: SchemaDescriptor;

    fn cached_id() -> ComponentId;
    fn bind_id(id: ComponentId);
    fn read_component_bytes(bytes: &[u8]) -> Self;
    fn write_component_bytes(&self, bytes: &mut [u8]);
}

/// Trait implemented by `#[derive(Event)]` (`ECS-11`).
pub trait Event: Copy + Send + Sync + Default + 'static {
    const SCHEMA: SchemaDescriptor;

    fn read_event_bytes(bytes: &[u8]) -> Self;
    fn write_event_bytes(&self, bytes: &mut [u8]);
}

/// Trait implemented by `#[derive(Tune)]` (`DIR-6`).
pub trait Tune: Copy + Send + Sync + Default + 'static {
    const SCHEMA: SchemaDescriptor;

    fn read_tune_bytes(bytes: &[u8]) -> Self;
    fn write_tune_bytes(&self, bytes: &mut [u8]);
}

/// Trait implemented by `#[derive(ClientIntent)]` for client->server validated RPC commands (`NET-4`).
pub trait ClientIntent: Copy + Send + Sync + Default + 'static {
    const SCHEMA: SchemaDescriptor;

    fn read_intent_bytes(bytes: &[u8]) -> Self;
    fn write_intent_bytes(&self, bytes: &mut [u8]);
}

/// Pairs a component's static `SchemaDescriptor` with its `AtomicU16` ID binder (`ECS-5`).
#[derive(Clone, Copy, Debug)]
pub struct ComponentBinding {
    pub schema: SchemaDescriptor,
    pub bind_id: fn(ComponentId),
}

impl ComponentBinding {
    #[must_use]
    pub const fn of<C: Component>() -> Self {
        Self {
            schema: C::SCHEMA,
            bind_id: C::bind_id,
        }
    }
}

/// Process runtime role (`NET-1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimRole {
    #[default]
    Standalone,
    Server,
    Client,
}

impl SimRole {
    #[must_use]
    pub const fn is_authority(self) -> bool {
        matches!(self, Self::Standalone | Self::Server)
    }

    #[must_use]
    pub const fn has_presentation(self) -> bool {
        matches!(self, Self::Standalone | Self::Client)
    }
}

/// Fixed simulation step phase (`ECS-10`).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SystemPhase {
    PreSim = 0,
    #[default]
    Gameplay = 1,
    Physics = 2,
    PostSim = 3,
}

/// Network execution domain of a system (`NET-1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemDomain {
    /// Runs on `Standalone` and `Server` (default).
    #[default]
    Authority,
    /// Runs on `Standalone`, `Server`, and inside `Client` `Predictor` local step/replay.
    Predicted,
    /// Runs on `Standalone` and `Client` presentation frames.
    Presentation,
}

impl SystemDomain {
    #[must_use]
    pub const fn runs_in_role(self, role: SimRole, is_prediction_step: bool) -> bool {
        if is_prediction_step {
            return matches!(self, Self::Predicted);
        }
        match (self, role) {
            (Self::Authority | Self::Predicted | Self::Presentation, SimRole::Standalone) => true,
            (Self::Authority | Self::Predicted, SimRole::Server) => true,
            (Self::Predicted | Self::Presentation, SimRole::Client) => true,
            (Self::Presentation, SimRole::Server) | (Self::Authority, SimRole::Client) => false,
        }
    }
}

/// Descriptor for one registered gameplay system (`ECS-10`, `HOT-1`).
#[derive(Clone, Copy, Debug)]
pub struct SystemDescriptor {
    pub slug: &'static str,
    pub phase: SystemPhase,
    pub domain: SystemDomain,
    pub before: &'static [&'static str],
    pub after: &'static [&'static str],
    pub run: fn(&mut SystemCtx<'_>),
}

impl SystemDescriptor {
    #[must_use]
    pub const fn new(slug: &'static str, run: fn(&mut SystemCtx<'_>)) -> Self {
        Self {
            slug,
            phase: SystemPhase::Gameplay,
            domain: SystemDomain::Authority,
            before: &[],
            after: &[],
            run,
        }
    }

    #[must_use]
    pub const fn in_phase(mut self, phase: SystemPhase) -> Self {
        self.phase = phase;
        self
    }

    #[must_use]
    pub const fn in_domain(mut self, domain: SystemDomain) -> Self {
        self.domain = domain;
        self
    }

    #[must_use]
    pub const fn before(mut self, deps: &'static [&'static str]) -> Self {
        self.before = deps;
        self
    }

    #[must_use]
    pub const fn after(mut self, deps: &'static [&'static str]) -> Self {
        self.after = deps;
        self
    }
}

/// Terrain height/material grid sample emitted by a `ProcGenStage` (`PG-1`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TerrainSample {
    pub height: f32,
    pub material_id: u16,
}

/// Seeded procedural prop/foliage placement emitted by a `ProcGenStage` (`PG-1`).
#[derive(Clone, Debug, PartialEq)]
pub struct ScatterPlacement {
    pub tag: &'static str,
    pub prefab_or_asset: &'static str,
    pub local_position: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub instance_seed: u64,
}

/// Procedural triangle mesh buffer emitted by a `ProcGenStage` (`PG-1`).
#[derive(Clone, Debug, PartialEq)]
pub struct ProcMeshData {
    pub tag: &'static str,
    pub material_key: AssetId,
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    /// Optional `[tx, ty, tz, handedness]` tangents; auto-generated via MikkTSpace in `evaluate_chunk` when empty.
    pub tangents: Vec<[f32; 4]>,
    pub colors: Vec<[u8; 4]>,
    pub indices: Vec<u32>,
    pub base_color: [f32; 4],
    pub emissive: [f32; 3],
    pub roughness: f32,
    pub metallic: f32,
    pub uv_scale: [f32; 2],
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    pub alpha_masked: bool,
    pub emits_into_gi: bool,
    pub walkable_collider: bool,
    /// Whether `walkable_collider` triangles also contribute walkable surfaces during `NavTile` baking (`NAV-1`).
    /// Defaults to `true`; set `false` on exterior shadow-sealing roofs or unplayable architectural caps.
    pub nav_walkable: bool,
}

impl Default for ProcMeshData {
    fn default() -> Self {
        Self {
            tag: "",
            material_key: AssetId::NONE,
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            tangents: Vec::new(),
            colors: Vec::new(),
            indices: Vec::new(),
            base_color: [1.0, 1.0, 1.0, 1.0],
            emissive: [0.0, 0.0, 0.0],
            roughness: 0.85,
            metallic: 0.0,
            uv_scale: [1.0, 1.0],
            alpha_cutoff: 0.5,
            double_sided: false,
            alpha_masked: false,
            emits_into_gi: true,
            walkable_collider: false,
            nav_walkable: true,
        }
    }
}

/// Collected deterministic output of one `ProcGenStage` for a single chunk (`PG-1`).
#[derive(Clone, Debug, Default)]
pub struct ChunkGenOutput {
    pub height_grid_resolution: u32,
    pub height_samples: Vec<TerrainSample>,
    pub scatter: Vec<ScatterPlacement>,
    pub meshes: Vec<ProcMeshData>,
    /// Authored static collision volumes in chunk-local coordinates.
    /// IDs must be unique across the chunk's stages and distinct from entity and terrain IDs.
    pub static_colliders: Vec<sgl_physics::Collider<Vec3>>,
    /// Bake navigation from this stage's mesh surfaces and obstacles. Use its explicit volumes
    /// for gameplay collision instead of deriving physical colliders from the render triangles.
    pub nav_from_meshes: bool,
}

/// Context passed to a background worker thread running a `ProcGenStage` (`PG-1`).
pub struct ChunkGenCtx {
    pub world_seed: u64,
    pub chunk: ChunkCoord,
    pub chunk_size: f32,
    pub rng: SplitMix64,
}

/// Descriptor for one deterministic procedural world generation stage (`PG-1`).
#[derive(Clone, Copy, Debug)]
pub struct ProcGenDescriptor {
    pub slug: &'static str,
    pub priority: i32,
    pub generate: fn(&mut ChunkGenCtx, &mut ChunkGenOutput),
}

/// Result of a compiled Rust playtest/audit probe (`AGT-11`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProbeOutcome {
    pub passed: bool,
    pub ticks_run: u64,
    pub message: String,
    pub metrics: serde_json::Value,
}

/// Descriptor for a hot-loadable Rust playtest bot or Monte Carlo scenario (`AGT-11`).
#[derive(Clone, Copy, Debug)]
pub struct ProbeDescriptor {
    pub slug: &'static str,
    pub description: &'static str,
    pub step_bot: fn(&mut SystemCtx<'_>, u64) -> Option<ProbeOutcome>,
}

/// Enumerate deterministic asset models as an asset path and material-path/submesh pairs.
pub type ProceduralModels = fn(&mut dyn FnMut(&str, &[(String, ChunkVisualMesh)]));

/// Complete gameplay module table shared between static `rlib` linkage and `dev-hot` `cdylib` swaps (`HOT-1`).
#[derive(Clone, Copy, Debug)]
pub struct LogicVTable {
    pub header: LogicModuleHeader,
    pub components: &'static [ComponentBinding],
    pub events: &'static [SchemaDescriptor],
    pub tuners: &'static [SchemaDescriptor],
    pub intents: &'static [SchemaDescriptor],
    pub systems: &'static [SystemDescriptor],
    pub procgen_stages: &'static [ProcGenDescriptor],
    pub procedural_models: Option<ProceduralModels>,
    pub probes: &'static [ProbeDescriptor],
}

/// 3D raycast result returned across `WorldHost` (`PHYS-5`, `D-15`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit3d {
    pub entity: Option<EntityId>,
    pub collider_id: u64,
    pub distance: f32,
    pub point: WorldPos3d,
    pub normal: Vec3,
    pub lineage: LineageId,
}

/// Host ECS & simulation callbacks backing `SystemCtx` without exposing internal storage crates (`ARCH-2`).
#[allow(clippy::type_complexity)]
pub trait WorldHost {
    fn tick(&self) -> u64;
    fn dt_f64(&self) -> f64;
    fn fixed_dt(&self) -> f32;
    fn role(&self) -> SimRole;
    fn random_u64(&mut self) -> u64;

    // Entity & component immediate inspection
    fn is_alive(&self, entity: EntityId) -> bool;
    fn entity_flags(&self, entity: EntityId) -> Option<EntityFlags>;
    fn component_id_by_slug(&self, slug: &str) -> Option<ComponentId>;
    /// A fresh world and a migrated world may use the same code with
    /// different slot assignments. A cached ID is only a lookup hint.
    fn resolve_component_id(&self, slug: &str, _cached: ComponentId) -> Option<ComponentId> {
        self.component_id_by_slug(slug)
    }
    fn read_component_raw(&self, entity: EntityId, comp: ComponentId, out: &mut [u8]) -> bool;

    // Zero-steady-state-allocation page iteration (`ECS-6`, `ARCH-4`)
    fn for_each_read_pages(
        &self,
        required: &[ComponentId],
        without: &[ComponentId],
        visit: &mut dyn FnMut(&[EntityId], &[&[u8]]),
    );

    fn for_each_write_single_pages(
        &mut self,
        write_comp: ComponentId,
        read_comps: &[ComponentId],
        without: &[ComponentId],
        visit: &mut dyn FnMut(&[EntityId], &mut [u8], &[&[u8]]),
    );

    // Deferred deterministic structural & component commands (`ECS-10`)
    fn reserve_entity(&mut self) -> EntityId;
    fn queue_spawn(
        &mut self,
        entity: EntityId,
        parent: Option<EntityId>,
        flags: EntityFlags,
        name: SymbolId,
    );
    fn queue_despawn(&mut self, entity: EntityId);
    fn queue_insert_raw(&mut self, entity: EntityId, comp: ComponentId, bytes: &[u8]);
    fn queue_remove(&mut self, entity: EntityId, comp: ComponentId);

    // Typed double-buffered events (`ECS-11`)
    fn emit_event_raw(&mut self, event_slug_hash: u64, bytes: &[u8]);
    fn read_events_raw(&self, event_slug_hash: u64, visit: &mut dyn FnMut(&[u8]));

    // Validated client->server RPC intents (`NET-4`)
    fn send_intent_raw(&mut self, player: u32, intent_slug_hash: u64, bytes: &[u8]) {
        let _ = (player, intent_slug_hash, bytes);
    }
    fn read_intents_raw(&self, intent_slug_hash: u64, visit: &mut dyn FnMut(u32, &[u8])) {
        let _ = (intent_slug_hash, visit);
    }

    // Tuneable singleton resources
    fn read_tuner_raw(&self, slug_hash: u64, out: &mut [u8]) -> bool;
    fn write_tuner_raw(&mut self, slug_hash: u64, bytes: &[u8]) -> bool;

    // CoW Host Arena (`ECS-7`)
    fn intern_symbol(&mut self, text: &str) -> SymbolId;
    fn resolve_symbol(&self, id: SymbolId) -> Option<&str>;
    fn alloc_blob(&mut self, bytes: &[u8]) -> BlobId;
    fn read_blob(&self, id: BlobId) -> Option<&[u8]>;

    // Player inputs (`NET-4`)
    fn players(&self) -> &[u32];
    fn action_held(&self, player: u32, action_hash: u64) -> bool;
    fn action_value(&self, player: u32, action_hash: u64) -> f32;
    fn set_bot_action(&mut self, player: u32, action: &str, held: bool, value: f32);
    fn player_aim(&self, player: u32) -> PlayerAim {
        let _ = player;
        PlayerAim::default()
    }
    fn set_bot_aim(&mut self, player: u32, yaw: f32, pitch: f32) {
        let _ = (player, yaw, pitch);
    }
    fn pointer_capture_requested(&self) -> bool {
        false
    }
    fn set_pointer_capture_requested(&mut self, requested: bool) {
        let _ = requested;
    }
    fn request_scene_load(&mut self) {}
    /// Logical presentation viewport `(width, height)` in UI points (excluded from simulation
    /// digests so clients at different resolutions stay bit-identical).
    fn viewport_size(&self) -> glam::Vec2 {
        glam::Vec2::new(1280.0, 720.0)
    }
    /// Logical presentation cursor position `(x, y)` in UI points (excluded from simulation
    /// digests).
    fn cursor_position(&self) -> glam::Vec2 {
        glam::Vec2::new(-1.0, -1.0)
    }
    /// Smoothed real wall-clock frame time in milliseconds (excluded from simulation digests).
    fn frame_time_ms(&self) -> f32 {
        16.666_666
    }

    // Spatial & NavMesh queries populated by `mycelium-world` (`PHYS-3`, `NAV-3`)
    fn chunk_size(&self) -> f32 {
        32.0
    }

    fn raycast3d(
        &self,
        origin_chunk: ChunkCoord,
        origin_local: Vec3,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
    ) -> Option<RayHit3d> {
        self.raycast3d_ignoring(
            WorldPos3d::new(origin_chunk, origin_local),
            dir,
            max_dist,
            mask,
            None,
        )
    }

    fn raycast3d_ignoring(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_entity: Option<EntityId>,
    ) -> Option<RayHit3d> {
        let _ = (origin, dir, max_dist, mask, ignore_entity);
        None
    }

    fn cast_sphere3d(
        &self,
        origin: WorldPos3d,
        radius: f32,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_entity: Option<EntityId>,
    ) -> Option<SphereCastHit3d> {
        let _ = (origin, radius, dir, max_dist, mask, ignore_entity);
        None
    }

    fn overlap_sphere3d(
        &self,
        center: WorldPos3d,
        radius: f32,
        mask: u32,
        out: &mut [OverlapHit3d],
    ) -> usize {
        let _ = (center, radius, mask, out);
        0
    }

    fn ground_under3d(
        &self,
        pos: WorldPos3d,
        radius: f32,
        max_drop: f32,
        mask: u32,
    ) -> Option<GroundHit3d> {
        let _ = (pos, radius, max_drop, mask);
        None
    }

    fn nav_find_path(
        &self,
        profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &mut [WorldPos3d],
    ) -> Option<usize> {
        let _ = (profile_id, start, goal, out_waypoints);
        None
    }

    fn nav_closest_point(
        &self,
        profile_id: u32,
        pos: WorldPos3d,
        search_radius: f32,
    ) -> Option<WorldPos3d> {
        let _ = (profile_id, pos, search_radius);
        None
    }

    fn nav_is_reachable(&self, profile_id: u32, start: WorldPos3d, goal: WorldPos3d) -> bool {
        let _ = (profile_id, start, goal);
        false
    }
}

/// Ergonomic, zero-allocation typed execution context handed to every `game-logic` system (`ECS-10`).
pub struct SystemCtx<'w> {
    host: &'w mut dyn WorldHost,
}

impl<'w> SystemCtx<'w> {
    pub fn new(host: &'w mut dyn WorldHost) -> Self {
        Self { host }
    }

    #[inline]
    pub fn tick(&self) -> u64 {
        self.host.tick()
    }

    #[inline]
    pub fn dt(&self) -> f32 {
        self.host.fixed_dt()
    }

    #[inline]
    pub fn dt_f64(&self) -> f64 {
        self.host.dt_f64()
    }

    #[inline]
    pub fn role(&self) -> SimRole {
        self.host.role()
    }

    #[inline]
    pub fn random_u64(&mut self) -> u64 {
        self.host.random_u64()
    }

    #[inline]
    pub fn random_f32(&mut self) -> f32 {
        ((self.host.random_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }

    #[inline]
    pub fn is_alive(&self, entity: EntityId) -> bool {
        self.host.is_alive(entity)
    }

    /// Resolve a component in the current world, using its module cache as a hint.
    #[inline]
    pub fn resolve_id<C: Component>(&self) -> Option<ComponentId> {
        self.host
            .resolve_component_id(C::SCHEMA.slug, C::cached_id())
    }

    /// Read a copy of component `C` on `entity`.
    pub fn get<C: Component>(&self, entity: EntityId) -> Option<C> {
        let cid = self.resolve_id::<C>()?;
        let mut buf = [0u8; 512];
        let sz = core::mem::size_of::<C>();
        if sz <= buf.len() {
            if self.host.read_component_raw(entity, cid, &mut buf[..sz]) {
                Some(C::read_component_bytes(&buf[..sz]))
            } else {
                None
            }
        } else {
            let mut heap = vec![0u8; sz];
            if self.host.read_component_raw(entity, cid, &mut heap) {
                Some(C::read_component_bytes(&heap))
            } else {
                None
            }
        }
    }

    /// Zero-allocation read-only iteration over all entities carrying `C1`.
    pub fn for_each1<C1: Component>(&self, mut f: impl FnMut(EntityId, C1)) {
        let Some(id1) = self.resolve_id::<C1>() else {
            return;
        };
        let sz1 = core::mem::size_of::<C1>();
        self.host
            .for_each_read_pages(&[id1], &[], &mut |ids, cols| {
                let c1 = cols[0];
                for (i, &eid) in ids.iter().enumerate() {
                    let v1 = C1::read_component_bytes(&c1[i * sz1..(i + 1) * sz1]);
                    f(eid, v1);
                }
            });
    }

    /// Zero-allocation read-only iteration over all entities carrying `(C1, C2)`.
    pub fn for_each2<C1: Component, C2: Component>(&self, mut f: impl FnMut(EntityId, C1, C2)) {
        let (Some(id1), Some(id2)) = (self.resolve_id::<C1>(), self.resolve_id::<C2>()) else {
            return;
        };
        let sz1 = core::mem::size_of::<C1>();
        let sz2 = core::mem::size_of::<C2>();
        self.host
            .for_each_read_pages(&[id1, id2], &[], &mut |ids, cols| {
                let (c1, c2) = (cols[0], cols[1]);
                for (i, &eid) in ids.iter().enumerate() {
                    let v1 = C1::read_component_bytes(&c1[i * sz1..(i + 1) * sz1]);
                    let v2 = C2::read_component_bytes(&c2[i * sz2..(i + 1) * sz2]);
                    f(eid, v1, v2);
                }
            });
    }

    /// Zero-copy, zero-allocation mutable SIMD slice iteration over a `Pod` component column (`D-6`, `ARCH-4`).
    pub fn for_each_pod_slice_mut<W: Component + Pod>(
        &mut self,
        mut f: impl FnMut(&[EntityId], &mut [W]),
    ) {
        let Some(wid) = self.resolve_id::<W>() else {
            return;
        };
        self.host
            .for_each_write_single_pages(wid, &[], &[], &mut |ids, wbytes, _| {
                let slice: &mut [W] = bytemuck::cast_slice_mut(wbytes);
                f(ids, slice);
            });
    }

    /// Zero-allocation mutable iteration over `W`, optionally reading `R1`.
    pub fn for_each_mut_with1<W: Component, R1: Component>(
        &mut self,
        mut f: impl FnMut(EntityId, &mut W, R1),
    ) {
        let (Some(wid), Some(r1id)) = (self.resolve_id::<W>(), self.resolve_id::<R1>()) else {
            return;
        };
        let wsz = core::mem::size_of::<W>();
        let r1sz = core::mem::size_of::<R1>();
        self.host
            .for_each_write_single_pages(wid, &[r1id], &[], &mut |ids, wbytes, rcols| {
                let r1bytes = rcols[0];
                for (i, &eid) in ids.iter().enumerate() {
                    let wslice = &mut wbytes[i * wsz..(i + 1) * wsz];
                    let mut wval = W::read_component_bytes(wslice);
                    let r1val = R1::read_component_bytes(&r1bytes[i * r1sz..(i + 1) * r1sz]);
                    f(eid, &mut wval, r1val);
                    wval.write_component_bytes(wslice);
                }
            });
    }

    /// Zero-allocation mutable iteration over `W` alone.
    pub fn for_each_mut<W: Component>(&mut self, mut f: impl FnMut(EntityId, &mut W)) {
        let Some(wid) = self.resolve_id::<W>() else {
            return;
        };
        let wsz = core::mem::size_of::<W>();
        self.host
            .for_each_write_single_pages(wid, &[], &[], &mut |ids, wbytes, _| {
                for (i, &eid) in ids.iter().enumerate() {
                    let wslice = &mut wbytes[i * wsz..(i + 1) * wsz];
                    let mut wval = W::read_component_bytes(wslice);
                    f(eid, &mut wval);
                    wval.write_component_bytes(wslice);
                }
            });
    }

    /// Reserve a new entity ID and queue its creation at the phase command flush (`ECS-10`).
    pub fn spawn(&mut self) -> EntityBuilder<'_, 'w> {
        let id = self.host.reserve_entity();
        self.host
            .queue_spawn(id, None, EntityFlags::DEFAULT_ACTOR, SymbolId::EMPTY);
        EntityBuilder { ctx: self, id }
    }

    /// Queue creation of a static prop/architecture entity (`EntityFlags::DEFAULT_STATIC`, `D-20`).
    pub fn spawn_static(&mut self) -> EntityBuilder<'_, 'w> {
        let id = self.host.reserve_entity();
        self.host
            .queue_spawn(id, None, EntityFlags::DEFAULT_STATIC, SymbolId::EMPTY);
        EntityBuilder { ctx: self, id }
    }

    /// Queue creation of a child entity under `parent`.
    pub fn spawn_child(&mut self, parent: EntityId) -> EntityBuilder<'_, 'w> {
        let id = self.host.reserve_entity();
        self.host.queue_spawn(
            id,
            Some(parent),
            EntityFlags::DEFAULT_ACTOR,
            SymbolId::EMPTY,
        );
        EntityBuilder { ctx: self, id }
    }

    /// Queue entity removal (and recursive descendant removal) at phase flush.
    pub fn despawn(&mut self, entity: EntityId) {
        self.host.queue_despawn(entity);
    }

    /// Queue component insertion/overwrite on `entity` at phase flush.
    pub fn insert<C: Component>(&mut self, entity: EntityId, component: C) {
        let Some(cid) = self.resolve_id::<C>() else {
            return;
        };
        let sz = core::mem::size_of::<C>();
        let mut stack_buf = [0u8; 512];
        if sz <= stack_buf.len() {
            component.write_component_bytes(&mut stack_buf[..sz]);
            self.host.queue_insert_raw(entity, cid, &stack_buf[..sz]);
        } else {
            let mut heap_buf = vec![0u8; sz];
            component.write_component_bytes(&mut heap_buf);
            self.host.queue_insert_raw(entity, cid, &heap_buf);
        }
    }

    /// Queue removal of component `C` from `entity`.
    pub fn remove<C: Component>(&mut self, entity: EntityId) {
        if let Some(cid) = self.resolve_id::<C>() {
            self.host.queue_remove(entity, cid);
        }
    }

    /// Emit a typed gameplay event into the double-buffered event ring (`ECS-11`).
    pub fn emit<E: Event>(&mut self, event: E) {
        let sz = core::mem::size_of::<E>();
        let mut stack_buf = [0u8; 512];
        if sz <= stack_buf.len() {
            event.write_event_bytes(&mut stack_buf[..sz]);
            self.host
                .emit_event_raw(E::SCHEMA.slug_hash, &stack_buf[..sz]);
        } else {
            let mut heap_buf = vec![0u8; sz];
            event.write_event_bytes(&mut heap_buf);
            self.host.emit_event_raw(E::SCHEMA.slug_hash, &heap_buf);
        }
    }

    /// Iterate all active events of type `E` without heap allocation (`ECS-11`).
    pub fn read_events<E: Event>(&self, mut visit: impl FnMut(E)) {
        self.host
            .read_events_raw(E::SCHEMA.slug_hash, &mut |bytes| {
                visit(E::read_event_bytes(bytes));
            });
    }

    /// Transmit a declared `#[derive(ClientIntent)]` RPC command from the local player (`NET-4`).
    pub fn send_intent<I: ClientIntent>(&mut self, intent: I) {
        let player = self.players().first().copied().unwrap_or(0);
        self.send_intent_as(player, intent);
    }

    /// Transmit a declared `#[derive(ClientIntent)]` RPC command tagged with `player` (`NET-4`).
    pub fn send_intent_as<I: ClientIntent>(&mut self, player: u32, intent: I) {
        let sz = core::mem::size_of::<I>();
        let mut stack_buf = [0u8; 512];
        if sz <= stack_buf.len() {
            intent.write_intent_bytes(&mut stack_buf[..sz]);
            self.host
                .send_intent_raw(player, I::SCHEMA.slug_hash, &stack_buf[..sz]);
        } else {
            let mut heap_buf = vec![0u8; sz];
            intent.write_intent_bytes(&mut heap_buf);
            self.host
                .send_intent_raw(player, I::SCHEMA.slug_hash, &heap_buf);
        }
    }

    /// Iterate all incoming validated `(player_id, I)` client intents on `Standalone` or `Server` (`NET-4`).
    pub fn read_intents<I: ClientIntent>(&self, mut visit: impl FnMut(u32, I)) {
        self.host
            .read_intents_raw(I::SCHEMA.slug_hash, &mut |player, bytes| {
                visit(player, I::read_intent_bytes(bytes));
            });
    }

    /// Read a `#[derive(Tune)]` singleton tuning struct (returns `T::default()` if unset).
    pub fn tuner<T: Tune>(&self) -> T {
        let sz = core::mem::size_of::<T>();
        let mut stack_buf = [0u8; 512];
        if sz <= stack_buf.len() {
            if self
                .host
                .read_tuner_raw(T::SCHEMA.slug_hash, &mut stack_buf[..sz])
            {
                T::read_tune_bytes(&stack_buf[..sz])
            } else {
                T::default()
            }
        } else {
            let mut heap_buf = vec![0u8; sz];
            if self.host.read_tuner_raw(T::SCHEMA.slug_hash, &mut heap_buf) {
                T::read_tune_bytes(&heap_buf)
            } else {
                T::default()
            }
        }
    }

    pub fn intern_symbol(&mut self, text: &str) -> SymbolId {
        self.host.intern_symbol(text)
    }

    /// Normalize, intern into the host `Arena`, and return the deterministic `AssetId` for `path`.
    pub fn asset(&mut self, path: &str) -> AssetId {
        let norm = mycelium_schema::normalize_asset_path(path);
        if norm.is_empty() {
            return AssetId::NONE;
        }
        let _ = self.intern_symbol(&norm);
        AssetId::from_path(&norm)
    }

    pub fn resolve_symbol(&self, id: SymbolId) -> Option<&str> {
        self.host.resolve_symbol(id)
    }

    pub fn alloc_blob(&mut self, bytes: &[u8]) -> BlobId {
        self.host.alloc_blob(bytes)
    }

    pub fn read_blob(&self, id: BlobId) -> Option<&[u8]> {
        self.host.read_blob(id)
    }

    pub fn players(&self) -> &[u32] {
        self.host.players()
    }

    pub fn action_held(&self, player: u32, action: &str) -> bool {
        self.host.action_held(player, fnv1a_64(action.as_bytes()))
    }

    pub fn action_value(&self, player: u32, action: &str) -> f32 {
        self.host.action_value(player, fnv1a_64(action.as_bytes()))
    }

    pub fn set_bot_action(&mut self, player: u32, action: &str, held: bool, value: f32) {
        self.host.set_bot_action(player, action, held, value);
    }

    #[inline]
    pub fn chunk_size(&self) -> f32 {
        self.host.chunk_size()
    }

    #[inline]
    pub fn player_aim(&self, player: u32) -> PlayerAim {
        self.host.player_aim(player)
    }

    #[inline]
    pub fn set_bot_aim(&mut self, player: u32, yaw: f32, pitch: f32) {
        self.host.set_bot_aim(player, yaw, pitch);
    }

    #[inline]
    pub fn pointer_capture_requested(&self) -> bool {
        self.host.pointer_capture_requested()
    }

    #[inline]
    pub fn set_pointer_capture_requested(&mut self, requested: bool) {
        self.host.set_pointer_capture_requested(requested);
    }

    /// Present this tick's loading HUD while the new scene streams and warms up.
    /// Set the destination camera now. Start gameplay and audio on the next tick.
    /// Only the interactive 3D window waits, so headless ticks remain deterministic.
    #[inline]
    pub fn request_scene_load(&mut self) {
        self.host.request_scene_load();
    }

    /// Logical presentation viewport `(width, height)` in UI points (`Presentation` HUD layout).
    #[inline]
    #[must_use]
    pub fn viewport_size(&self) -> glam::Vec2 {
        self.host.viewport_size()
    }

    /// Logical presentation cursor position `(x, y)` in UI points (`Presentation` UI hover/click).
    #[inline]
    #[must_use]
    pub fn cursor_position(&self) -> glam::Vec2 {
        self.host.cursor_position()
    }

    /// Smoothed wall-clock frame duration in milliseconds (`Presentation` FPS/frametime HUD).
    #[inline]
    #[must_use]
    pub fn frame_time_ms(&self) -> f32 {
        self.host.frame_time_ms()
    }

    pub fn raycast3d(
        &self,
        origin_chunk: ChunkCoord,
        origin_local: Vec3,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
    ) -> Option<RayHit3d> {
        self.host
            .raycast3d(origin_chunk, origin_local, dir, max_dist, mask)
    }

    pub fn raycast3d_ignoring(
        &self,
        origin: WorldPos3d,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_entity: Option<EntityId>,
    ) -> Option<RayHit3d> {
        self.host
            .raycast3d_ignoring(origin, dir, max_dist, mask, ignore_entity)
    }

    pub fn cast_sphere3d(
        &self,
        origin: WorldPos3d,
        radius: f32,
        dir: Vec3,
        max_dist: f32,
        mask: u32,
        ignore_entity: Option<EntityId>,
    ) -> Option<SphereCastHit3d> {
        self.host
            .cast_sphere3d(origin, radius, dir, max_dist, mask, ignore_entity)
    }

    /// Populate `out` with deduplicated colliders overlapping `(center, radius)` in deterministic
    /// ascending `collider_id` order and return the populated sub-slice (`ARCH-4`).
    pub fn overlap_sphere3d<'a>(
        &self,
        center: WorldPos3d,
        radius: f32,
        mask: u32,
        out: &'a mut [OverlapHit3d],
    ) -> &'a [OverlapHit3d] {
        let n = self
            .host
            .overlap_sphere3d(center, radius, mask, out)
            .min(out.len());
        &out[..n]
    }

    /// Stack-buffered (`128` capacity) visitor convenience wrapper around [`Self::overlap_sphere3d`].
    pub fn visit_overlap_sphere3d(
        &self,
        center: WorldPos3d,
        radius: f32,
        mask: u32,
        mut visit: impl FnMut(OverlapHit3d),
    ) {
        let mut buf = [OverlapHit3d::EMPTY; 128];
        for &hit in self.overlap_sphere3d(center, radius, mask, &mut buf) {
            visit(hit);
        }
    }

    pub fn ground_under3d(
        &self,
        pos: WorldPos3d,
        radius: f32,
        max_drop: f32,
        mask: u32,
    ) -> Option<GroundHit3d> {
        self.host.ground_under3d(pos, radius, max_drop, mask)
    }

    /// Compute a string-pulled NavMesh path into caller-owned `out_waypoints` with zero heap allocations (`ARCH-4`).
    pub fn nav_find_path<'a>(
        &self,
        profile_id: u32,
        start: WorldPos3d,
        goal: WorldPos3d,
        out_waypoints: &'a mut [WorldPos3d],
    ) -> Option<&'a [WorldPos3d]> {
        let n = self
            .host
            .nav_find_path(profile_id, start, goal, out_waypoints)?;
        Some(&out_waypoints[..n.min(out_waypoints.len())])
    }

    pub fn nav_closest_point(
        &self,
        profile_id: u32,
        pos: WorldPos3d,
        search_radius: f32,
    ) -> Option<WorldPos3d> {
        self.host.nav_closest_point(profile_id, pos, search_radius)
    }

    pub fn nav_is_reachable(&self, profile_id: u32, start: WorldPos3d, goal: WorldPos3d) -> bool {
        self.host.nav_is_reachable(profile_id, start, goal)
    }

    /// Escape hatch to underlying `WorldHost` for engine subsystems.
    pub fn raw_host(&mut self) -> &mut dyn WorldHost {
        self.host
    }
}

/// Fluent entity spawner returned by [`SystemCtx::spawn`].
pub struct EntityBuilder<'a, 'w> {
    ctx: &'a mut SystemCtx<'w>,
    id: EntityId,
}

impl EntityBuilder<'_, '_> {
    #[inline]
    pub fn id(&self) -> EntityId {
        self.id
    }

    pub fn with<C: Component>(self, component: C) -> Self {
        self.ctx.insert(self.id, component);
        self
    }
}

/// Safe macro used inside `#![forbid(unsafe_code)]` `game-logic` crates to publish a `LogicVTable` (`HOT-1`).
#[macro_export]
macro_rules! export_game {
    (
        components: [$($comp:ty),* $(,)?],
        events: [$($ev:ty),* $(,)?],
        tuners: [$($tune:ty),* $(,)?],
        systems: [$($sys:expr),* $(,)?],
        procgen: [$($pg:expr),* $(,)?],
        probes: [$($probe:expr),* $(,)?] $(,)? $(procedural_models: $models:expr $(,)?)?
    ) => {
        $crate::export_game!(
            components: [$($comp),*],
            events: [$($ev),*],
            tuners: [$($tune),*],
            intents: [],
            systems: [$($sys),*],
            procgen: [$($pg),*],
            probes: [$($probe),*],
            $(procedural_models: $models,)?
        );
    };
    (
        components: [$($comp:ty),* $(,)?],
        events: [$($ev:ty),* $(,)?],
        tuners: [$($tune:ty),* $(,)?],
        intents: [$($intent:ty),* $(,)?],
        systems: [$($sys:expr),* $(,)?],
        procgen: [$($pg:expr),* $(,)?],
        probes: [$($probe:expr),* $(,)?] $(,)? $(procedural_models: $models:expr $(,)?)?
    ) => {
        #[allow(dead_code)]
        pub static MYCELIUM_HEADER: $crate::LogicModuleHeader =
            $crate::LogicModuleHeader::current();

        static __MYCELIUM_COMPONENTS: &[$crate::ComponentBinding] = &[
            $($crate::ComponentBinding::of::<$comp>()),*
        ];
        static __MYCELIUM_EVENTS: &[$crate::schema::SchemaDescriptor] = &[
            $(<$ev as $crate::Event>::SCHEMA),*
        ];
        static __MYCELIUM_TUNERS: &[$crate::schema::SchemaDescriptor] = &[
            $(<$tune as $crate::Tune>::SCHEMA),*
        ];
        static __MYCELIUM_INTENTS: &[$crate::schema::SchemaDescriptor] = &[
            $(<$intent as $crate::ClientIntent>::SCHEMA),*
        ];
        static __MYCELIUM_SYSTEMS: &[$crate::SystemDescriptor] = &[
            $($sys),*
        ];
        static __MYCELIUM_PROCGEN: &[$crate::ProcGenDescriptor] = &[
            $($pg),*
        ];
        static __MYCELIUM_PROBES: &[$crate::ProbeDescriptor] = &[
            $($probe),*
        ];

        pub static MYCELIUM_VTABLE: $crate::LogicVTable = $crate::LogicVTable {
            header: $crate::LogicModuleHeader::current(),
            components: __MYCELIUM_COMPONENTS,
            events: __MYCELIUM_EVENTS,
            tuners: __MYCELIUM_TUNERS,
            intents: __MYCELIUM_INTENTS,
            systems: __MYCELIUM_SYSTEMS,
            procgen_stages: __MYCELIUM_PROCGEN,
            procedural_models: $crate::export_game!(@models $($models)?),
            probes: __MYCELIUM_PROBES,
        };

        #[must_use]
        pub fn logic_vtable() -> &'static $crate::LogicVTable {
            &MYCELIUM_VTABLE
        }
    };
    (@models $models:expr) => { Some($models) };
    (@models) => { None };
}

/// Built-in or module-declared `#[derive(Tune)]` schema binding.
#[derive(Clone, Copy, Debug)]
pub struct TunerBinding {
    pub schema: SchemaDescriptor,
}

impl TunerBinding {
    #[must_use]
    pub const fn of<T: Tune>() -> Self {
        Self { schema: T::SCHEMA }
    }
}

/// Returns the built-in engine component bindings registered automatically in every `World`.
#[must_use]
pub fn builtin_component_bindings() -> &'static [ComponentBinding] {
    use crate::builtins::{
        AnimationState3d, AudioEmitter3d, AudioSettings, AuditPlacement3d, BoneAttachment3d,
        BonePose3d, Camera3d, Collider3d, DirectionalLight3d, Environment3d, GameplayPause, Mesh3d,
        Mover2d, Mover3d, NavAgent3d, NavLink3d, PointSpotLight3d, Sprite2d, Text2d, Transform2d,
        Transform3d, WorldTransform3d,
    };
    use crate::graphics::{
        Decal3d, Glow3d, GraphicsSettings3d, HdrEffect3d, LiveSpecularProbe3d, PreloadAsset3d,
        SkyLayer3d,
    };
    static BUILTINS: &[ComponentBinding] = &[
        ComponentBinding::of::<Transform2d>(),
        ComponentBinding::of::<Transform3d>(),
        ComponentBinding::of::<WorldTransform3d>(),
        ComponentBinding::of::<Mover2d>(),
        ComponentBinding::of::<Mover3d>(),
        ComponentBinding::of::<Collider3d>(),
        ComponentBinding::of::<NavAgent3d>(),
        ComponentBinding::of::<NavLink3d>(),
        ComponentBinding::of::<AuditPlacement3d>(),
        ComponentBinding::of::<Mesh3d>(),
        ComponentBinding::of::<AnimationState3d>(),
        ComponentBinding::of::<BoneAttachment3d>(),
        ComponentBinding::of::<Camera3d>(),
        ComponentBinding::of::<DirectionalLight3d>(),
        ComponentBinding::of::<PointSpotLight3d>(),
        ComponentBinding::of::<Environment3d>(),
        ComponentBinding::of::<AudioEmitter3d>(),
        ComponentBinding::of::<AudioSettings>(),
        ComponentBinding::of::<Sprite2d>(),
        ComponentBinding::of::<Text2d>(),
        ComponentBinding::of::<GraphicsSettings3d>(),
        ComponentBinding::of::<Decal3d>(),
        ComponentBinding::of::<LiveSpecularProbe3d>(),
        ComponentBinding::of::<Glow3d>(),
        ComponentBinding::of::<HdrEffect3d>(),
        ComponentBinding::of::<SkyLayer3d>(),
        ComponentBinding::of::<PreloadAsset3d>(),
        ComponentBinding::of::<crate::PlanarReflector3d>(),
        ComponentBinding::of::<crate::ParticlePool3d>(),
        ComponentBinding::of::<crate::ParticleBurst3d>(),
        ComponentBinding::of::<crate::FogField3d>(),
        ComponentBinding::of::<crate::RayEmission3d>(),
        ComponentBinding::of::<crate::WaterField3d>(),
        ComponentBinding::of::<crate::WaterObstacle3d>(),
        ComponentBinding::of::<crate::WaterCaustics3d>(),
        ComponentBinding::of::<crate::WaterMedium3d>(),
        ComponentBinding::of::<crate::Ocean3d>(),
        ComponentBinding::of::<GameplayPause>(),
        ComponentBinding::of::<BonePose3d>(),
    ];
    BUILTINS
}

/// Returns the built-in engine `#[derive(Tune)]` bindings resolved lazily by `World::tuner_json` / `patch_tuner_json`.
#[must_use]
pub fn builtin_tuner_bindings() -> &'static [TunerBinding] {
    use crate::builtins::Environment3d;
    use crate::graphics::GraphicsSettings3d;
    static TUNERS: &[TunerBinding] = &[
        TunerBinding::of::<Environment3d>(),
        TunerBinding::of::<GraphicsSettings3d>(),
    ];
    TUNERS
}

/// Returns the built-in engine event descriptors registered automatically in every `World`.
#[must_use]
pub fn builtin_event_schemas() -> &'static [SchemaDescriptor] {
    use crate::builtins::{CollisionEvent3d, CrushEvent3d, PlaySoundEvent};
    static EVENTS: &[SchemaDescriptor] = &[
        CollisionEvent3d::SCHEMA,
        CrushEvent3d::SCHEMA,
        PlaySoundEvent::SCHEMA,
    ];
    EVENTS
}
