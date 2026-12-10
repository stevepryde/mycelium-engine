//! 64 KiB Copy-on-Write archetype ECS, host `Arena`, causal trace, rewind ring,
//! and transactional hot-reload state engine (`mycelium-ecs`).

pub mod archetype;
pub mod arena;
pub mod entity;
pub mod events;
pub mod host;
pub mod migration;
pub mod net_support;
pub mod page;
pub mod query;
pub mod reflect;
pub mod rewind;
pub mod schedule;
pub mod trace;
pub mod world;

pub use archetype::{
    Archetype, ArchetypeLayout, ArchetypePage, CacheLine, ColumnLayout, DirtyTicks, PageBacking,
    STACK_QUERY_COLS,
};
pub use arena::Arena;
pub use entity::{EntityDirectory, EntitySlot, SLOT_PAGE_LEN};
pub use events::{
    CommandBuffer, DEFAULT_MAX_EVENTS_PER_STEP, EventRegistry, PlayerActionEntry,
    PlayerActionFrame, PlayerAimEntry, PlayerInputState, QueuedCommand, SOUND_EVENT_RING_CAP,
    SoundEventRing, TunerEntry, TunerRegistry,
};
pub use host::HostWithBackends;
pub use net_support::{IntentRegistry, RawClientIntent};
pub use page::{DEFAULT_MAX_POOLED_PAGES, PAGE_BYTES, PageData, PagePool, make_page_mut};
pub use query::{ArchetypeStorage, AuthoredBaselineStore};
pub use reflect::{EntityQueryFilter, EntitySummary};
pub use rewind::{
    DEFAULT_KEYFRAME_INTERVAL, DEFAULT_MAX_KEYFRAMES, RewindError, RewindRing, WorldSnapshot,
};
pub use schedule::{
    ComponentEntry, ComponentRegistry, ComponentSource, MigrationReport, ScheduledSystem,
    SystemSchedule,
};
pub use trace::{CausalTraceRing, TRACE_RING_CAPACITY, TraceEntry, TraceFilter, TraceKind};
pub use world::{StepOutcome, World};
