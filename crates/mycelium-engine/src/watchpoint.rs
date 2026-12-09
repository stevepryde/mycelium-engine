//! Zero-compile `WatchpointPredicate` evaluator over live and forked ECS worlds (`AGT-9`, `AGT-10`).

use std::collections::BTreeMap;

use mycelium_api::WorldHost;
use mycelium_ecs::World;
use mycelium_protocol::{CompareOp, WatchpointPredicate};
use mycelium_schema::{EntityId, encode_field_json};
use serde_json::{Value as Json, json};

/// Stateful tracker evaluating a slice of [`WatchpointPredicate`]s across simulation ticks.
pub struct WatchpointTracker {
    predicates: Vec<WatchpointPredicate>,
    /// Previous observed field JSON per `(predicate_idx, entity_raw)` for `CompareOp::Changed`.
    baselines: BTreeMap<(usize, u64), Json>,
}

/// Details returned when a [`WatchpointPredicate`] fires on a tick.
#[derive(Clone, Debug)]
pub struct WatchpointHit {
    pub index: usize,
    pub tick: u64,
    pub entity: u64,
    pub component: String,
    pub field: String,
    pub value: Json,
}

impl WatchpointHit {
    #[must_use]
    pub fn to_json(&self) -> Json {
        json!({
            "watchpoint_index": self.index,
            "tick": self.tick,
            "entity": self.entity,
            "component": self.component,
            "field": self.field,
            "value": self.value,
        })
    }
}

impl WatchpointTracker {
    /// Initialize a tracker and capture pre-step baseline field values for `CompareOp::Changed`.
    #[must_use]
    pub fn new(world: &World, predicates: Vec<WatchpointPredicate>) -> Self {
        let mut tracker = Self {
            predicates,
            baselines: BTreeMap::new(),
        };
        tracker.seed_baselines(world);
        tracker
    }

    pub fn is_empty(&self) -> bool {
        self.predicates.is_empty()
    }

    fn seed_baselines(&mut self, world: &World) {
        for (idx, pred) in self.predicates.iter().enumerate() {
            if pred.op != CompareOp::Changed {
                continue;
            }
            for (eid, val) in read_matching_fields(world, pred) {
                self.baselines.insert((idx, eid.raw()), val);
            }
        }
    }

    /// Evaluate all predicates against `world` at the current tick, returning the first triggered watchpoint.
    pub fn check(&mut self, world: &World) -> Option<WatchpointHit> {
        for (idx, pred) in self.predicates.iter().enumerate() {
            for (eid, current_val) in read_matching_fields(world, pred) {
                let matched = if pred.op == CompareOp::Changed {
                    let prev = self.baselines.insert((idx, eid.raw()), current_val.clone());
                    prev.is_some_and(|old| old != current_val)
                } else {
                    compare_json(pred.op, &current_val, &pred.value)
                };
                if matched {
                    return Some(WatchpointHit {
                        index: idx,
                        tick: world.tick(),
                        entity: eid.raw(),
                        component: pred.component.clone(),
                        field: pred.field.clone(),
                        value: current_val,
                    });
                }
            }
        }
        None
    }
}

/// Evaluate a single stateless predicate (e.g., `TacticalStep::Assert`).
#[must_use]
pub fn evaluate_predicate_once(world: &World, pred: &WatchpointPredicate) -> bool {
    for (_eid, val) in read_matching_fields(world, pred) {
        if compare_json(pred.op, &val, &pred.value) {
            return true;
        }
    }
    false
}

fn read_matching_fields(world: &World, pred: &WatchpointPredicate) -> Vec<(EntityId, Json)> {
    let Some(cid) = world.components().id_by_slug(&pred.component) else {
        return Vec::new();
    };
    let schema = world.components().schema(cid);
    let Some(field_desc) = schema.field(&pred.field) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    if let Some(raw_id) = pred.entity {
        let Some(eid) = EntityId::from_raw(raw_id) else {
            return out;
        };
        let mut buf = vec![0u8; schema.size];
        if world.read_component_raw(eid, cid, &mut buf) {
            let slice = &buf[field_desc.offset..field_desc.offset + field_desc.size];
            out.push((
                eid,
                encode_field_json(field_desc.kind, slice, world.arena()),
            ));
        }
        return out;
    }

    world.for_each_read_pages(&[cid], &[], &mut |ids, cols| {
        let col = cols[0];
        let row_sz = schema.size;
        for (i, &eid) in ids.iter().enumerate() {
            let row = &col[i * row_sz..(i + 1) * row_sz];
            let slice = &row[field_desc.offset..field_desc.offset + field_desc.size];
            out.push((
                eid,
                encode_field_json(field_desc.kind, slice, world.arena()),
            ));
        }
    });
    out
}

fn compare_json(op: CompareOp, lhs: &Json, rhs: &Json) -> bool {
    if let (Some(a), Some(b)) = (lhs.as_f64(), rhs.as_f64()) {
        return match op {
            CompareOp::Eq => (a - b).abs() <= f64::EPSILON,
            CompareOp::Ne => (a - b).abs() > f64::EPSILON,
            CompareOp::Lt => a < b,
            CompareOp::Le => a <= b,
            CompareOp::Gt => a > b,
            CompareOp::Ge => a >= b,
            CompareOp::Changed => false,
        };
    }
    match op {
        CompareOp::Eq => lhs == rhs,
        CompareOp::Ne => lhs != rhs,
        CompareOp::Lt | CompareOp::Le | CompareOp::Gt | CompareOp::Ge => {
            if let (Some(a), Some(b)) = (lhs.as_str(), rhs.as_str()) {
                match op {
                    CompareOp::Lt => a < b,
                    CompareOp::Le => a <= b,
                    CompareOp::Gt => a > b,
                    CompareOp::Ge => a >= b,
                    _ => false,
                }
            } else {
                false
            }
        }
        CompareOp::Changed => false,
    }
}
