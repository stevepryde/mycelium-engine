//! Client prediction state (`PredictedAvatarState`), remote `SnapshotBuffer` interpolation,
//! AOI application, and reconciliation helpers (`NET-5`, `NET-6`, `NET-7`).

use std::time::Duration;

use glam::Vec3;
use mycelium_api::{
    BonePose3d, Component, Mover3d, NavQueryBackend, SpatialQueryBackend, WorldPos3d,
    WorldTransform3d,
};
use mycelium_ecs::World;
use mycelium_schema::{ChunkCoord, ComponentFlags, EntityFlags, EntityId};
use rustc_hash::{FxHashMap, FxHashSet};
use sgl_core::prediction::{
    Correction, Playback, Predictor, ReconcileError, Sampled, SnapshotBuffer,
};
use sgl_net::DisconnectReason;

use crate::interpolation::resolve_component_id;
use crate::net_wire::{AoiEntitySpawn, NetInputFrame, QuantizedDeltaBatch, QuantizedEntityDelta};
use crate::runner::SimRunner;

/// Configuration for [`crate::net_client::NetClient`].
#[derive(Clone, Debug)]
pub struct NetClientConfig {
    pub interp_delay_ticks: u64,
    pub max_extrapolate_ticks: u64,
    pub predictor_capacity: usize,
    pub correction_fade: Duration,
    pub snap_distance: f32,
    pub dev_auto_rejoin: bool,
    pub content_manifest_hash: [u8; 32],
    pub player_name: String,
}

impl Default for NetClientConfig {
    fn default() -> Self {
        Self {
            interp_delay_ticks: 3,
            max_extrapolate_ticks: 4,
            predictor_capacity: 128,
            correction_fade: Duration::from_millis(100),
            snap_distance: 4.0,
            dev_auto_rejoin: true,
            content_manifest_hash: [0u8; 32],
            player_name: "Player".to_string(),
        }
    }
}

/// Lifecycle connection state of [`crate::net_client::NetClient`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetClientState {
    Connecting,
    Handshaking,
    AwaitingSchemaSync { reason: String },
    Refused { reason: String },
    Joined,
    Disconnected { reason: DisconnectReason },
}

/// Dynamic chunk/region delta received on `LANE_BULK` (`NET-8`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BulkChunkDelta {
    pub chunk: ChunkCoord,
    pub revision: u64,
    pub payload: Vec<u8>,
}

/// Predicted local avatar state held inside `sgl_core::prediction::Predictor` (`NET-5`).
#[derive(Clone, Debug)]
pub struct PredictedAvatarState {
    pub chunk_size: f32,
    pub transform: Option<WorldTransform3d>,
    pub mover: Option<Mover3d>,
    /// Sorted `(schema.slug_hash, raw_bytes)` for extra `ComponentFlags::PREDICTED` components.
    pub extra_predicted: Vec<(u64, Vec<u8>)>,
}

impl PartialEq for PredictedAvatarState {
    fn eq(&self, other: &Self) -> bool {
        let tf_eq = match (self.transform, other.transform) {
            (Some(a), Some(b)) => {
                let delta = WorldPos3d::new(a.chunk, a.local_position)
                    .delta_to(WorldPos3d::new(b.chunk, b.local_position), self.chunk_size);
                delta.length() <= 5e-4
                    && a.rotation.normalize().dot(b.rotation.normalize()).abs() >= 0.9999
                    && (a.scale - b.scale).length() <= 1e-3
            }
            (None, None) => true,
            _ => false,
        };
        let mv_eq = match (self.mover, other.mover) {
            (Some(a), Some(b)) => {
                a.grounded == b.grounded && (a.velocity - b.velocity).length() <= 0.02
            }
            (None, None) => true,
            _ => false,
        };
        tf_eq && mv_eq && self.extra_predicted == other.extra_predicted
    }
}

impl PredictedAvatarState {
    /// Capture `WorldTransform3d`, `Mover3d`, and any extra `PREDICTED` components from `world`.
    #[must_use]
    pub fn capture(world: &World, entity: EntityId, chunk_size: f32) -> Self {
        let transform = world.get_component::<WorldTransform3d>(entity);
        let mover = world.get_component::<Mover3d>(entity);
        let mut extra_predicted = Vec::new();
        if let Some(slot) = world.entities().get(entity) {
            let arch = &world.archetypes().archetypes[slot.archetype_id as usize];
            let page = &arch.pages[slot.page_idx as usize];
            for (col_idx, col) in arch.layout.columns.iter().enumerate() {
                let schema = world.components().schema(col.component);
                if !schema.flags.contains(ComponentFlags::PREDICTED)
                    || schema.slug == WorldTransform3d::SCHEMA.slug
                    || schema.slug == Mover3d::SCHEMA.slug
                {
                    continue;
                }
                let cell = page.read_cell(&arch.layout, col_idx, slot.row_idx as usize);
                extra_predicted.push((schema.slug_hash, cell.to_vec()));
            }
            extra_predicted.sort_unstable_by_key(|(h, _)| *h);
        }
        Self {
            chunk_size,
            transform,
            mover,
            extra_predicted,
        }
    }

    /// Write this predicted state back onto `entity` inside `world`.
    pub fn apply_to_world(&self, world: &mut World, entity: EntityId) {
        if let Some(wt) = self.transform {
            let _ = world.insert_component(entity, wt);
        }
        if let Some(mv) = self.mover {
            let _ = world.insert_component(entity, mv);
        }
        for (slug_hash, bytes) in &self.extra_predicted {
            if let Some(&cid) = world.components().by_hash.get(slug_hash) {
                let _ = world.insert_raw(entity, cid, bytes);
            }
        }
    }
}

/// Snapshot-interpolated pose for non-predicted remote entities (`NET-6`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RemoteEntityPose {
    pub transform: WorldTransform3d,
    pub velocity: Vec3,
}

impl RemoteEntityPose {
    #[must_use]
    pub fn interpolate(a: &Self, b: &Self, t: f32, chunk_size: f32) -> Self {
        let pa = WorldPos3d::new(a.transform.chunk, a.transform.local_position);
        let pb = WorldPos3d::new(b.transform.chunk, b.transform.local_position);
        let delta = pa.delta_to(pb, chunk_size);
        let pos = pa.add_offset(delta * t, chunk_size);
        let mut wt = a.transform;
        wt.chunk = pos.chunk;
        wt.local_position = pos.local;
        wt.rotation = a
            .transform
            .rotation
            .normalize()
            .slerp(b.transform.rotation.normalize(), t);
        wt.scale = a.transform.scale.lerp(b.transform.scale, t);
        Self {
            transform: wt,
            velocity: a.velocity.lerp(b.velocity, t),
        }
    }

    #[must_use]
    pub fn extrapolate(newest: &Self, ticks: f32, dt: f32, chunk_size: f32) -> Self {
        let pos = WorldPos3d::new(newest.transform.chunk, newest.transform.local_position)
            .add_offset(newest.velocity * (dt * ticks), chunk_size);
        let mut wt = newest.transform;
        wt.chunk = pos.chunk;
        wt.local_position = pos.local;
        Self {
            transform: wt,
            velocity: newest.velocity,
        }
    }
}

pub(crate) struct ClientReplicationState {
    pub player_id: Option<u32>,
    pub avatar_entity: Option<EntityId>,
    pub chunk_size: f32,
    pub server_tick_hz: u32,
    pub initial_next_tick: u64,
    pub has_reconciled: bool,
    pub last_server_tick: u64,
    pub last_delta_server_tick: u64,
    pub received_delta_entities: FxHashSet<EntityId>,
    pub estimated_server_tick: u64,
    pub last_acked_aim: (f32, f32),
    pub last_server_avatar_state: Option<PredictedAvatarState>,
    pub predictor: Option<Predictor<NetInputFrame, PredictedAvatarState>>,
    pub correction: Correction<Vec3>,
    pub remote_buffers: FxHashMap<EntityId, SnapshotBuffer<RemoteEntityPose>>,
}

impl ClientReplicationState {
    pub fn new(correction_fade: Duration) -> Self {
        Self {
            player_id: None,
            avatar_entity: None,
            chunk_size: 32.0,
            server_tick_hz: 60,
            initial_next_tick: 1,
            has_reconciled: false,
            last_server_tick: 0,
            last_delta_server_tick: 0,
            received_delta_entities: FxHashSet::default(),
            estimated_server_tick: 0,
            last_acked_aim: (0.0, 0.0),
            last_server_avatar_state: None,
            predictor: None,
            correction: Correction::new(correction_fade),
            remote_buffers: FxHashMap::default(),
        }
    }

    pub fn apply_aoi_enter(
        &mut self,
        spawns: Vec<AoiEntitySpawn>,
        world: &mut World,
        config: &NetClientConfig,
    ) {
        let playback = Playback {
            delay_ticks: config.interp_delay_ticks,
            max_extrapolation_ticks: config.max_extrapolate_ticks,
        };
        let buf_cap = (config.interp_delay_ticks as usize + 16).max(16);

        for spawn in spawns {
            let _ = world.spawn_replicated_with_id(
                spawn.entity,
                spawn.parent,
                spawn.flags,
                spawn.name.as_deref(),
                spawn.lineage,
            );
            apply_extra_components(world, spawn.entity, &spawn.components);
            if Some(spawn.entity) == self.avatar_entity {
                let state = PredictedAvatarState::capture(world, spawn.entity, self.chunk_size);
                self.last_server_avatar_state = Some(state.clone());
                if self.predictor.is_none() {
                    self.predictor = Some(Predictor::new(
                        state,
                        self.initial_next_tick,
                        config.predictor_capacity.max(1),
                    ));
                }
            } else if let Some(wt) = world.get_component::<WorldTransform3d>(spawn.entity) {
                let velocity = world
                    .get_component::<Mover3d>(spawn.entity)
                    .map_or(Vec3::ZERO, |m| m.velocity);
                let buf = self
                    .remote_buffers
                    .entry(spawn.entity)
                    .or_insert_with(|| SnapshotBuffer::new(buf_cap, playback));
                let _ = buf.insert_recent(
                    self.last_server_tick,
                    RemoteEntityPose {
                        transform: wt,
                        velocity,
                    },
                );
            }
        }
    }

    pub fn apply_aoi_exit(&mut self, exits: &[EntityId], world: &mut World) {
        for &entity in exits {
            if entity.is_local()
                || world
                    .entities()
                    .get(entity)
                    .is_some_and(|s| s.flags.contains(EntityFlags::LOCAL_ONLY))
            {
                continue;
            }
            if Some(entity) != self.avatar_entity {
                world.despawn_immediate(entity);
                self.remote_buffers.remove(&entity);
            }
        }
    }

    /// Returns whether to advance the interpolation clock to a new server tick.
    pub fn apply_delta_batch(
        &mut self,
        batch: QuantizedDeltaBatch,
        sim: &mut SimRunner,
        world: &mut World,
        spatial: &dyn SpatialQueryBackend,
        nav: &dyn NavQueryBackend,
        config: &NetClientConfig,
    ) -> bool {
        if batch.server_tick < self.last_delta_server_tick {
            return false;
        }
        // The server can split a tick over several datagrams, but sends each entity once.
        let new_tick = batch.server_tick > self.last_delta_server_tick;
        if new_tick {
            self.received_delta_entities.clear();
            self.last_delta_server_tick = batch.server_tick;
            self.last_server_tick = self.last_server_tick.max(batch.server_tick);
        }

        let playback = Playback {
            delay_ticks: config.interp_delay_ticks,
            max_extrapolation_ticks: config.max_extrapolate_ticks,
        };
        let buf_cap = (config.interp_delay_ticks as usize + 16).max(16);
        let mut avatar_delta: Option<&QuantizedEntityDelta> = None;

        let pose = resolve_component_id::<BonePose3d>(world);
        for delta in &batch.deltas {
            if !self.received_delta_entities.insert(delta.entity) {
                continue;
            }
            // Each received entity carries its complete set of replicated
            // extras. A removed override must release both local and remote rigs.
            if let Some(id) = pose
                && !delta
                    .extra_components
                    .iter()
                    .any(|(hash, _)| *hash == BonePose3d::SCHEMA.slug_hash)
            {
                world.remove_raw(delta.entity, id);
            }
            if Some(delta.entity) == self.avatar_entity {
                avatar_delta = Some(delta);
                continue;
            }
            if !world.entities().is_alive(delta.entity) {
                continue;
            }
            apply_extra_components(world, delta.entity, &delta.extra_components);
            if let Some(qm) = delta.mover {
                let mut mv = world
                    .get_component::<Mover3d>(delta.entity)
                    .unwrap_or_default();
                qm.apply_to(&mut mv);
                let _ = world.insert_component(delta.entity, mv);
            }
            let prev = self
                .remote_buffers
                .get(&delta.entity)
                .and_then(|b| b.newest().map(|(_, p)| *p))
                .unwrap_or_else(|| RemoteEntityPose {
                    transform: world
                        .get_component::<WorldTransform3d>(delta.entity)
                        .unwrap_or_default(),
                    velocity: world
                        .get_component::<Mover3d>(delta.entity)
                        .map_or(Vec3::ZERO, |m| m.velocity),
                });
            let transform = delta
                .transform
                .map_or(prev.transform, |qt| qt.dequantize(self.chunk_size));
            let velocity = delta.mover.map_or(prev.velocity, |qm| qm.velocity());
            let buf = self
                .remote_buffers
                .entry(delta.entity)
                .or_insert_with(|| SnapshotBuffer::new(buf_cap, playback));
            let _ = buf.insert_recent(
                batch.server_tick,
                RemoteEntityPose {
                    transform,
                    velocity,
                },
            );
        }

        if let Some(delta) = avatar_delta {
            self.update_server_avatar_baseline(delta, world);
            self.reconcile_avatar(
                batch.server_tick,
                batch.acked_input_tick,
                sim,
                world,
                spatial,
                nav,
                config,
            );
        }
        new_tick
    }

    fn update_server_avatar_baseline(&mut self, delta: &QuantizedEntityDelta, world: &mut World) {
        let Some(avatar) = self.avatar_entity else {
            return;
        };
        let baseline = self
            .last_server_avatar_state
            .get_or_insert_with(|| PredictedAvatarState::capture(world, avatar, self.chunk_size));
        if let Some(qt) = delta.transform {
            baseline.transform = Some(qt.dequantize(self.chunk_size));
        }
        if let Some(qm) = delta.mover {
            let mut mv = baseline.mover.unwrap_or_default();
            qm.apply_to(&mut mv);
            baseline.mover = Some(mv);
        }
        for (slug_hash, bytes) in &delta.extra_components {
            if let Some(cid) = world.components().by_hash.get(slug_hash).copied() {
                if world
                    .components()
                    .schema(cid)
                    .flags
                    .contains(ComponentFlags::PREDICTED)
                {
                    if let Some(entry) = baseline
                        .extra_predicted
                        .iter_mut()
                        .find(|(h, _)| h == slug_hash)
                    {
                        entry.1.clone_from(bytes);
                    } else {
                        baseline.extra_predicted.push((*slug_hash, bytes.clone()));
                        baseline.extra_predicted.sort_unstable_by_key(|(h, _)| *h);
                    }
                } else {
                    let _ = world.insert_raw(avatar, cid, bytes);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn reconcile_avatar(
        &mut self,
        server_tick: u64,
        acked_input_tick: u64,
        sim: &mut SimRunner,
        world: &mut World,
        spatial: &dyn SpatialQueryBackend,
        nav: &dyn NavQueryBackend,
        config: &NetClientConfig,
    ) {
        let (Some(player_id), Some(avatar), Some(mut predictor), Some(server_state)) = (
            self.player_id,
            self.avatar_entity,
            self.predictor.take(),
            self.last_server_avatar_state.clone(),
        ) else {
            return;
        };
        if !world.entities().is_alive(avatar)
            || (!self.has_reconciled && acked_input_tick + 1 < self.initial_next_tick)
        {
            self.predictor = Some(predictor);
            return;
        }

        let old_wt = predictor.state().transform;
        let cs = self.chunk_size;
        let pre_reconcile = world.snapshot();
        world.set_prediction_step(true);
        world.set_suppress_intent_outbound(true);
        if let Some((_, acked_frame)) = predictor.pending().find(|(t, _)| *t == acked_input_tick) {
            self.last_acked_aim = (acked_frame.yaw_rad(), acked_frame.pitch_rad());
        }
        world.seed_player_aim_baseline(player_id, self.last_acked_aim.0, self.last_acked_aim.1);

        let res = predictor.reconcile(acked_input_tick, server_state, |state, _tick, input| {
            state.apply_to_world(world, avatar);
            input.apply_to_world(world, player_id);
            sim.step_tick(world, spatial, nav, false);
            *state = PredictedAvatarState::capture(world, avatar, cs);
        });

        world.restore_snapshot(&pre_reconcile);
        world.set_suppress_intent_outbound(false);
        world.set_prediction_step(false);

        match res {
            Ok(reconciled) => {
                self.has_reconciled = true;
                predictor.state().apply_to_world(world, avatar);
                if reconciled.corrected
                    && let (Some(old), Some(new)) = (old_wt, predictor.state().transform)
                {
                    let delta = WorldPos3d::new(new.chunk, new.local_position)
                        .delta_to(WorldPos3d::new(old.chunk, old.local_position), cs);
                    if delta.length() < config.snap_distance {
                        self.correction.add(delta);
                    } else {
                        self.correction = Correction::new(config.correction_fade);
                    }
                }
            }
            Err((ReconcileError::Ahead { acked_tick, .. }, state)) => {
                self.has_reconciled = true;
                predictor.reset(state.clone(), acked_tick + 1);
                state.apply_to_world(world, avatar);
                self.correction = Correction::new(config.correction_fade);
            }
            Err((ReconcileError::Behind { .. }, state)) => {
                self.has_reconciled = true;
                predictor.reset(state.clone(), server_tick.max(acked_input_tick) + 1);
                state.apply_to_world(world, avatar);
                self.correction = Correction::new(config.correction_fade);
            }
        }
        self.predictor = Some(predictor);
    }

    pub fn sample_remote_entities(&self, world: &mut World, dt: f32) {
        let Some(wt_id) = resolve_component_id::<WorldTransform3d>(world) else {
            return;
        };
        let cs = self.chunk_size;
        let now_tick = self.estimated_server_tick;
        let mut wt_buf = [0u8; core::mem::size_of::<WorldTransform3d>()];
        for (&entity, buf) in &self.remote_buffers {
            if !world.entities().is_alive(entity) {
                continue;
            }
            let sampled = buf.sample_with(
                now_tick,
                0.0,
                |a, b, t| RemoteEntityPose::interpolate(a, b, t, cs),
                |newest, ticks| RemoteEntityPose::extrapolate(newest, ticks, dt, cs),
            );
            if let Some(s) = sampled {
                let pose = match s {
                    Sampled::Early(p)
                    | Sampled::Interpolated(p)
                    | Sampled::Extrapolated(p)
                    | Sampled::Held(p) => p,
                };
                pose.transform.write_component_bytes(&mut wt_buf);
                let _ = world.insert_raw(entity, wt_id, &wt_buf);
            }
        }
    }
}

pub(crate) fn apply_extra_components(
    world: &mut World,
    entity: EntityId,
    extra: &[(u64, Vec<u8>)],
) {
    for (slug_hash, bytes) in extra {
        if let Some(cid) = world.components().by_hash.get(slug_hash).copied() {
            let _ = world.insert_raw(entity, cid, bytes);
        }
    }
}
