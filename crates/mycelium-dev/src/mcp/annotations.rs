//! World annotations belong to the project, including when no game is running.
use glam::{DVec3, Vec3};
use mycelium_protocol::{
    AnnotationKind, AnnotationReply, AnnotationStatus, DirectorAnnotation, LineageInfo, SpatialPin,
    ToolContent, ToolOutcome, annotations,
};
use mycelium_schema::ChunkCoord;
use rmcp::model::Tool;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{DevHost, PROCESS_PARAM, schema};

pub(super) fn tools() -> [Tool; 4] {
    let id = json!({"type":"string","description":"Persistent annotation ID returned by list_annotations."});
    let revision =
        json!({"type":"integer","minimum":1,"description":"Revision shown by list_annotations."});
    let point = json!({"type":"array","items":{"type":"number"},"minItems":3,"maxItems":3,"description":"Global [x,y,z] metres."});
    [
        Tool::new(
            "list_annotations",
            "Read project notes, rules and the instruction inbox, even offline. Filter by source lineage, entity, pin or proximity. Entity IDs can change between sessions. Prefer lineage for durable references.",
            schema(
                json!({"type":"object","additionalProperties":false,"properties":{
                    "id":id, "kind":{"type":"string","enum":["note","rule","instruction"]},
                    "status":{"type":"string","enum":["saved","queued","working","needs_input","ready","resolved"]},
                    "entity":{"type":"integer"}, "pin":{"type":"string"},
                    "lineage":{"type":"string","description":"Source filename, stage, prefab or stamp substring."},
                    "near":{"type":"object","required":["pos","radius"],"properties":{"pos":point,"radius":{"type":"number","minimum":0}}}
                }}),
            ),
        ),
        Tool::new(
            "add_annotation",
            "Save an agent-authored note or rule. Supply from (existing annotation ID), entity, pos, or a Director pin/zone/clip. Omit all anchors for a world-wide note.",
            schema(
                json!({"type":"object","additionalProperties":false,"required":["text"],"properties":{
                    "text":{"type":"string"}, "kind":{"type":"string","enum":["note","rule"]},
                    "from":id, "entity":{"type":"integer"}, "pos":point,
                    "process":{"type":"string","description":PROCESS_PARAM},
                    "pin":{"type":"string"}, "zone":{"type":"string"}, "clip":{"type":"string"}
                }}),
            ),
        ),
        Tool::new(
            "update_annotation",
            "Reply, report instruction progress or edit an agent-authored note/rule. Include revision to avoid stale updates. Text edits require it. Humans accept results.",
            schema(
                json!({"type":"object","additionalProperties":false,"required":["id"],"properties":{
                    "id":id, "revision":revision, "reply":{"type":"string"}, "text":{"type":"string"},
                    "status":{"type":"string","enum":["working","needs_input","ready"]}
                }}),
            ),
        ),
        Tool::new(
            "delete_annotation",
            "Remove an agent-authored note or rule at its current revision.",
            schema(
                json!({"type":"object","additionalProperties":false,"required":["id","revision"],"properties":{"id":id,"revision":revision}}),
            ),
        ),
    ]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Near {
    pos: DVec3,
    radius: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    id: Option<String>,
    kind: Option<AnnotationKind>,
    status: Option<AnnotationStatus>,
    entity: Option<u64>,
    pin: Option<String>,
    lineage: Option<String>,
    near: Option<Near>,
}

fn named(actual: &str, name: &str) -> bool {
    actual.trim_start_matches('@') == name.trim_start_matches('@')
}

impl Filter {
    fn matches(&self, note: &DirectorAnnotation, size: f64) -> bool {
        if self.id.as_ref().is_some_and(|id| *id != note.id)
            || self.kind.is_some_and(|kind| kind != note.kind)
            || self.status.is_some_and(|status| status != note.status)
        {
            return false;
        }
        let by_pin = self.pin.is_some() || self.entity.is_some() || self.lineage.is_some();
        if !by_pin && self.near.is_none() {
            return true;
        }
        let global =
            |chunk: ChunkCoord, local: Vec3| chunk.to_ivec3().as_dvec3() * size + local.as_dvec3();
        if !by_pin && let (Some(near), Some(zone)) = (&self.near, &note.zone) {
            let delta = (global(zone.center_chunk, zone.center_local) - near.pos).abs();
            let half = zone.half_extents.as_dvec3();
            let outside = if zone.cylinder {
                let radial = delta.x.hypot(delta.z) - half.x.max(half.z);
                radial.max(0.).hypot((delta.y - half.y).max(0.))
            } else {
                (delta - half).max(DVec3::ZERO).length()
            };
            if outside <= near.radius {
                return true;
            }
        }
        note.pins.iter().any(|p| {
            self.pin.as_ref().is_none_or(|name| named(&p.name, name))
                && self.entity.is_none_or(|id| p.entity == Some(id))
                && self
                    .lineage
                    .as_ref()
                    .is_none_or(|s| serde_json::to_string(&p.lineage).is_ok_and(|l| l.contains(s)))
                && self.near.as_ref().is_none_or(|near| {
                    global(p.chunk, p.local_pos).distance(near.pos) <= near.radius
                })
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    text: String,
    #[serde(default)]
    kind: AnnotationKind,
    from: Option<String>,
    entity: Option<u64>,
    pos: Option<DVec3>,
    process: Option<String>,
    pin: Option<String>,
    zone: Option<String>,
    clip: Option<String>,
}

fn point_pin(pos: DVec3, size: f64) -> Result<SpatialPin, String> {
    let coords = (pos / size).floor();
    if !coords.is_finite()
        || coords.min_element() < f64::from(i32::MIN)
        || coords.max_element() > f64::from(i32::MAX)
    {
        return Err("Position outside the supported world".into());
    }
    Ok(SpatialPin {
        asset_path: None,
        name: String::new(),
        entity: None,
        global_pos: Some(pos.to_array()),
        chunk: ChunkCoord::from_ivec3(coords.as_ivec3()),
        local_pos: (pos - coords * size).as_vec3(),
        normal: Vec3::Y,
        lineage: LineageInfo::Dynamic,
        material: String::new(),
        walkable: false,
        nav_island: None,
        world_aabb: None,
        components: None,
        thumbnail_path: None,
    })
}

async fn entity_pin(
    host: &DevHost,
    process: Option<&str>,
    entity: u64,
) -> Result<SpatialPin, String> {
    let result = host
        .forward_tool(process, "inspect_entity", json!({"entity": entity}))
        .await?;
    let data: Value = match result {
        ToolOutcome::Ok { content } => match content.first() {
            Some(ToolContent::Text { text }) => {
                serde_json::from_str(text).map_err(|e| e.to_string())?
            }
            _ => return Err("No entity description returned".into()),
        },
        ToolOutcome::Error { message } => return Err(message),
        ToolOutcome::NotImplemented => return Err("inspect_entity unavailable".into()),
    };
    let pos = decode(data["world_pose"]["global_pos"].clone())
        .map_err(|_| "Entity has no 3D position")?;
    let mut pin = point_pin(pos, f64::from(host.config().chunk_size))?;
    pin.entity = Some(entity);
    pin.asset_path = data["asset_path"].as_str().map(str::to_owned);
    pin.name = data["name"]
        .as_str()
        .map_or_else(|| format!("@{entity}"), str::to_owned);
    pin.lineage = decode(data["lineage_info"].clone())?;
    pin.components = data.get("components").cloned();
    Ok(pin)
}

impl Add {
    async fn note(self, host: &DevHost) -> Result<DirectorAnnotation, String> {
        if self.kind == AnnotationKind::Instruction {
            return Err("Only a human in Director Mode can send an instruction".into());
        }
        let focus_target = self.pin.is_some() || self.zone.is_some() || self.clip.is_some();
        if [
            self.from.is_some(),
            self.entity.is_some(),
            self.pos.is_some(),
            focus_target,
        ]
        .into_iter()
        .filter(|v| *v)
        .count()
            > 1
        {
            return Err("Specify one of from, entity, pos or Director pin/zone/clip".into());
        }
        let mut note = DirectorAnnotation {
            text: self.text,
            author: "agent".into(),
            kind: self.kind,
            ..Default::default()
        };
        if let Some(id) = self.from {
            let source = find(host, &id)?;
            note.pins = source.pins;
            note.zone = source.zone;
            note.clip = source.clip;
            note.tick = source.tick;
            note.camera_chunk = source.camera_chunk;
            note.camera_local = source.camera_local;
            note.camera_forward = source.camera_forward;
            note.fov_y_degrees = source.fov_y_degrees;
            note.screenshot_path = source.screenshot_path;
            note.tape_path = source.tape_path;
        } else if focus_target {
            let id = host.resolve_process_id(self.process.as_deref())?;
            let focus = host
                .inner
                .processes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&id)
                .and_then(|p| p.director_focus.clone())
                .ok_or("No Director focus for that process")?;
            note.tick = focus.tick;
            note.camera_chunk = focus.camera_chunk;
            note.camera_local = focus.camera_local;
            note.camera_forward = focus.camera_forward;
            note.fov_y_degrees = focus.fov_y_degrees;
            if let Some(name) = self.pin {
                note.pins.push(
                    focus
                        .pins
                        .into_iter()
                        .find(|p| named(&p.name, &name))
                        .ok_or("Unknown Director pin")?,
                );
            }
            if let Some(name) = self.zone {
                note.zone = Some(
                    focus
                        .zones
                        .into_iter()
                        .find(|z| named(&z.name, &name))
                        .ok_or("Unknown Director zone")?,
                );
            }
            if let Some(name) = self.clip {
                note.clip = Some(
                    focus
                        .clips
                        .into_iter()
                        .find(|c| named(&c.name, &name))
                        .ok_or("Unknown Director clip")?,
                );
            }
        } else if let Some(entity) = self.entity {
            note.pins
                .push(entity_pin(host, self.process.as_deref(), entity).await?);
        } else if let Some(pos) = self.pos {
            let mut pin = point_pin(pos, f64::from(host.config().chunk_size))?;
            pin.name = "@point".to_owned();
            note.pins.push(pin);
        }
        Ok(note)
    }
}

fn find(host: &DevHost, id: &str) -> Result<DirectorAnnotation, String> {
    annotations::load(host.project_root())?
        .into_iter()
        .find(|n| n.id == id)
        .ok_or_else(|| format!("Unknown annotation {id}"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    id: String,
    revision: Option<u64>,
    text: Option<String>,
    reply: Option<String>,
    status: Option<AnnotationStatus>,
}

fn modify(host: &DevHost, edit: Edit, delete: bool) -> Result<Value, String> {
    let old = find(host, &edit.id)?;
    let root = host.project_root();
    if delete || edit.text.is_some() {
        if old.author != "agent" || old.kind == AnnotationKind::Instruction {
            return Err("Only agent-authored notes and rules may be edited or deleted".into());
        }
        if edit.revision.is_none() {
            return Err("Use the current revision from list_annotations to edit or delete".into());
        }
    }
    if edit
        .revision
        .is_some_and(|revision| revision != old.revision)
    {
        return Err("Annotation changed. Reload with list_annotations.".into());
    }
    if delete {
        annotations::remove(root, &old)?;
        return Ok(json!({"deleted":old.id}));
    }
    let mut new = old.clone();
    if let Some(text) = edit.text {
        new.text = text;
    }
    if let Some(status) = edit.status {
        if old.kind != AnnotationKind::Instruction
            || old.status == AnnotationStatus::Resolved
            || !matches!(
                status,
                AnnotationStatus::Working | AnnotationStatus::NeedsInput | AnnotationStatus::Ready
            )
        {
            return Err("Progress can only be reported on open instructions".into());
        }
        new.status = status;
    }
    if let Some(reply) = edit.reply {
        if reply.trim().is_empty() {
            return Err("Reply cannot be empty".into());
        }
        new.replies.push(AnnotationReply {
            author: "agent".into(),
            text: reply,
        });
    }
    if new == old {
        return Ok(json!(old));
    }
    Ok(json!(annotations::replace(root, &old, new)?))
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|e| e.to_string())
}

pub(super) async fn call(host: &DevHost, name: &str, args: Value) -> Result<Value, String> {
    match name {
        "list_annotations" => {
            let filter: Filter = decode(args)?;
            if filter.near.as_ref().is_some_and(|n| n.radius < 0.) {
                return Err("radius must be non-negative".into());
            }
            let mut notes = annotations::load(host.project_root())?;
            notes.retain(|note| filter.matches(note, f64::from(host.config().chunk_size)));
            Ok(json!({"annotations":notes}))
        }
        "add_annotation" => {
            let note = decode::<Add>(args)?.note(host).await?;
            Ok(json!(annotations::insert(host.project_root(), note)?))
        }
        "update_annotation" | "delete_annotation" => {
            modify(host, decode(args)?, name == "delete_annotation")
        }
        _ => Err(format!("Unknown annotation tool {name}")),
    }
}
