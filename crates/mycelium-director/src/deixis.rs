//! Hybrid 3D cursor picking, `sgl-3d` selection outlines, `@pin` spatial deixis,
//! and `@zone` volume painting (`DIR-3`, `DIR-4`).

use glam::{Vec2, Vec3};
use mycelium_api::{NavQueryBackend, SpatialQueryBackend, WorldPos3d};
use mycelium_protocol::{LineageInfo, SpatialPin, SpatialZone};
use mycelium_schema::{EntityId, LineageId};

use crate::flycam::DirectorFlycam;

/// Search radius in metres used when checking NavMesh walkability at a placed `@pin` (`DIR-4`).
pub const PIN_NAV_SEARCH_RADIUS: f32 = 0.75;
/// Visible silhouette color for [`DeixisState::build_selection_outline`] (`DIR-3`).
pub const SELECTION_OUTLINE_VISIBLE_COLOR: [f32; 4] = [1.0, 0.84, 0.22, 1.0];
/// Occluded silhouette color for [`DeixisState::build_selection_outline`] (`DIR-3`).
pub const SELECTION_OUTLINE_HIDDEN_COLOR: [f32; 4] = [1.0, 0.65, 0.18, 0.40];

/// GPU-side pixel pick override returned by `Renderer` (`REN-12`, `DIR-3`).
#[derive(Clone, Debug, PartialEq)]
pub struct GpuPickHit {
    pub entity: Option<EntityId>,
    pub position: WorldPos3d,
    pub normal: Vec3,
    pub lineage: LineageId,
    pub material: String,
}

impl From<(EntityId, WorldPos3d, Vec3, LineageId)> for GpuPickHit {
    fn from((entity, position, normal, lineage): (EntityId, WorldPos3d, Vec3, LineageId)) -> Self {
        Self {
            entity: Some(entity),
            position,
            normal,
            lineage,
            material: String::new(),
        }
    }
}

/// Resolved target beneath the Director cursor (`DIR-3`).
#[derive(Clone, Debug, PartialEq)]
pub struct HoverTarget {
    pub position: WorldPos3d,
    pub normal: Vec3,
    pub entity: Option<EntityId>,
    pub lineage: LineageId,
    pub material: String,
    pub distance: f32,
    pub from_gpu: bool,
}

/// Active click-drag 3D volume paint preview (`DIR-4`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoneDrag {
    pub anchor: WorldPos3d,
    pub current: WorldPos3d,
}

impl ZoneDrag {
    /// Compute the preview [`SpatialZone`] bounds for this drag without consuming it.
    #[must_use]
    pub fn preview_zone(self, name: String, cylinder: bool, chunk_size: f32) -> SpatialZone {
        let delta = self.anchor.delta_to(self.current, chunk_size);
        let center = self.anchor.add_offset(delta * 0.5, chunk_size);
        let half_extents = Vec3::new(
            (delta.x.abs() * 0.5).max(0.25),
            (delta.y.abs() * 0.5).max(1.0),
            (delta.z.abs() * 0.5).max(0.25),
        );
        SpatialZone {
            name,
            center_chunk: center.chunk,
            center_local: center.local,
            half_extents,
            cylinder,
        }
    }
}

/// Spatial deixis state: cursor hover, selected entity, `@pin`s, and `@zone`s (`DIR-3`, `DIR-4`).
#[derive(Clone, Debug)]
pub struct DeixisState {
    pub hovered: Option<HoverTarget>,
    pub selected_entity: Option<EntityId>,
    pub selected_pin: Option<String>,
    pub renaming_pin: Option<String>,
    pub rename_draft: String,
    pub pins: Vec<SpatialPin>,
    pub zones: Vec<SpatialZone>,
    pub active_zone_drag: Option<ZoneDrag>,
    pub zone_shape_cylinder: bool,
    pub pin_thumbnail_dir: String,
    next_pin_index: u64,
    next_zone_index: u64,
}

impl Default for DeixisState {
    fn default() -> Self {
        Self {
            hovered: None,
            selected_entity: None,
            selected_pin: None,
            renaming_pin: None,
            rename_draft: String::new(),
            pins: Vec::new(),
            zones: Vec::new(),
            active_zone_drag: None,
            zone_shape_cylinder: false,
            pin_thumbnail_dir: ".mycelium/pins".to_string(),
            next_pin_index: 1,
            next_zone_index: 1,
        }
    }
}

impl DeixisState {
    /// Build a crisp `sgl_3d::Outline` with translucent occluded silhouette lines (`DIR-3`).
    #[cfg(feature = "render-3d")]
    #[must_use]
    pub fn build_selection_outline(selection_id: sgl_3d::SelectionId) -> sgl_3d::Outline {
        sgl_3d::Outline {
            selection: selection_id,
            width: 2.5,
            visible_color: SELECTION_OUTLINE_VISIBLE_COLOR,
            hidden_color: SELECTION_OUTLINE_HIDDEN_COLOR,
        }
    }

    /// Build a subtle `sgl_3d::Outline` for the currently hovered entity (`DIR-3`).
    #[cfg(feature = "render-3d")]
    #[must_use]
    pub fn build_hover_outline(selection_id: sgl_3d::SelectionId) -> sgl_3d::Outline {
        sgl_3d::Outline {
            selection: selection_id,
            width: 1.5,
            visible_color: [0.45, 0.78, 1.0, 0.95],
            hidden_color: [0.45, 0.78, 1.0, 0.25],
        }
    }

    /// Perform hybrid 3D cursor picking (`SpatialQueryBackend::pick_ray3d` + optional GPU override) (`DIR-3`).
    pub fn update_hover<S: SpatialQueryBackend + ?Sized>(
        &mut self,
        flycam: &DirectorFlycam,
        cursor_px: Vec2,
        viewport_px: Vec2,
        spatial: &S,
        max_dist: f32,
        gpu_override: Option<(EntityId, WorldPos3d, Vec3, LineageId)>,
    ) -> Option<&HoverTarget> {
        self.update_hover_with_gpu_hit(
            flycam,
            cursor_px,
            viewport_px,
            spatial,
            max_dist,
            gpu_override.map(GpuPickHit::from),
        )
    }

    /// Hybrid 3D cursor picking accepting a full [`GpuPickHit`] (supporting optional `entity` & `material`).
    pub fn update_hover_with_gpu_hit<S: SpatialQueryBackend + ?Sized>(
        &mut self,
        flycam: &DirectorFlycam,
        cursor_px: Vec2,
        viewport_px: Vec2,
        spatial: &S,
        max_dist: f32,
        gpu_override: Option<GpuPickHit>,
    ) -> Option<&HoverTarget> {
        let chunk_size = spatial.chunk_size();
        let (origin, dir) = flycam.unproject_cursor_ray(cursor_px, viewport_px);
        let spatial_hit = spatial.pick_ray3d(origin, dir, max_dist, u32::MAX);

        let spatial_target = spatial_hit.map(|hit| {
            let pos = origin.add_offset(dir * hit.distance, chunk_size);
            HoverTarget {
                position: pos,
                normal: hit.normal.normalize_or(Vec3::Y),
                entity: hit.entity,
                lineage: hit.lineage,
                material: "default".to_string(),
                distance: hit.distance,
                from_gpu: false,
            }
        });

        let combined = match (gpu_override, spatial_target) {
            (Some(gpu), Some(sp)) => {
                let gpu_pos = WorldPos3d::from_chunk_and_local_normalized(
                    gpu.position.chunk,
                    gpu.position.local,
                    chunk_size,
                );
                let gpu_dist = origin.delta_to(gpu_pos, chunk_size).length();
                // Physics/sensor hit wins only if it sits strictly in front of the GPU-picked surface
                // (e.g., invisible triggers/colliders/emitters per `DIR-3`).
                if sp.distance + 0.05 < gpu_dist {
                    Some(sp)
                } else {
                    Some(HoverTarget {
                        position: gpu_pos,
                        normal: gpu.normal.normalize_or(Vec3::Y),
                        entity: gpu.entity.or(sp.entity),
                        lineage: if gpu.lineage == LineageId::DYNAMIC {
                            sp.lineage
                        } else {
                            gpu.lineage
                        },
                        material: if gpu.material.is_empty() {
                            sp.material
                        } else {
                            gpu.material
                        },
                        distance: gpu_dist,
                        from_gpu: true,
                    })
                }
            }
            (Some(gpu), None) => {
                let gpu_pos = WorldPos3d::from_chunk_and_local_normalized(
                    gpu.position.chunk,
                    gpu.position.local,
                    chunk_size,
                );
                let gpu_dist = origin.delta_to(gpu_pos, chunk_size).length();
                Some(HoverTarget {
                    position: gpu_pos,
                    normal: gpu.normal.normalize_or(Vec3::Y),
                    entity: gpu.entity,
                    lineage: gpu.lineage,
                    material: if gpu.material.is_empty() {
                        "default".to_string()
                    } else {
                        gpu.material
                    },
                    distance: gpu_dist,
                    from_gpu: true,
                })
            }
            (None, Some(sp)) => Some(sp),
            (None, None) => None,
        };

        self.hovered = combined;
        self.hovered.as_ref()
    }

    /// Select the currently hovered entity (if any).
    pub fn select_hovered(&mut self) -> Option<EntityId> {
        let entity = self.hovered.as_ref().and_then(|h| h.entity);
        self.selected_entity = entity;
        entity
    }

    /// Place a numbered `@1`, `@2`, ... [`SpatialPin`] at `hit` (`DIR-4`).
    pub fn place_pin<N: NavQueryBackend + ?Sized>(
        &mut self,
        hit: &HoverTarget,
        nav: &N,
        resolve_lineage: &dyn Fn(LineageId) -> LineageInfo,
        thumbnail_path: Option<String>,
    ) -> SpatialPin {
        let idx = self.next_pin_index;
        self.next_pin_index += 1;
        let name = format!("@{idx}");
        let walkable = nav
            .closest_nav_point(0, hit.position, PIN_NAV_SEARCH_RADIUS)
            .is_some();
        let lineage = resolve_lineage(hit.lineage);
        let material = if hit.material.is_empty() {
            "default".to_string()
        } else {
            hit.material.clone()
        };
        let pin = SpatialPin {
            asset_path: None,
            name: name.clone(),
            chunk: hit.position.chunk,
            local_pos: hit.position.local,
            global_pos: Some(compute_global_pos(hit.position, 32.0)),
            normal: hit.normal,
            material,
            entity: hit.entity.map(EntityId::raw),
            lineage,
            walkable,
            nav_island: None,
            world_aabb: None,
            components: None,
            thumbnail_path,
        };
        self.pins.push(pin.clone());
        self.selected_pin = Some(name);
        self.selected_entity = hit.entity;
        pin
    }

    /// Default auto-captured `384×384` pin thumbnail path (`.mycelium/pins/pin_<idx>.png`) (`DIR-4`).
    #[must_use]
    pub fn next_default_thumbnail_path(&self) -> String {
        format!("{}/pin_{}.png", self.pin_thumbnail_dir, self.next_pin_index)
    }

    /// Rename an existing `@pin` inline, normalizing `@` prefix and rejecting duplicates (`DIR-4`).
    pub fn rename_pin(&mut self, old_name: &str, new_name: &str) -> Result<(), String> {
        let old_norm = normalize_sigil_name(old_name);
        let trimmed = new_name.trim().trim_start_matches('@');
        if trimmed.is_empty() {
            return Err("pin name cannot be empty".into());
        }
        let target_name = format!("@{trimmed}");
        let Some(idx) = self
            .pins
            .iter()
            .position(|p| p.name == old_name || p.name == old_norm)
        else {
            return Err(format!("pin `{old_name}` not found"));
        };
        if self
            .pins
            .iter()
            .enumerate()
            .any(|(i, p)| i != idx && p.name == target_name)
        {
            return Err(format!("pin `{target_name}` already exists"));
        }
        let old_actual = self.pins[idx].name.clone();
        self.pins[idx].name = target_name.clone();
        if self.selected_pin.as_deref() == Some(old_actual.as_str()) {
            self.selected_pin = Some(target_name.clone());
        }
        if self.renaming_pin.as_deref() == Some(old_actual.as_str()) {
            self.renaming_pin = Some(target_name);
        }
        Ok(())
    }

    /// Begin inline rename in the Director HUD for `pin_name`.
    pub fn begin_rename_pin(&mut self, pin_name: &str) -> bool {
        let norm = normalize_sigil_name(pin_name);
        if let Some(pin) = self
            .pins
            .iter()
            .find(|p| p.name == pin_name || p.name == norm)
        {
            self.renaming_pin = Some(pin.name.clone());
            self.rename_draft = pin.name.trim_start_matches('@').to_string();
            true
        } else {
            false
        }
    }

    /// Remove a single pin by name (`Right-Click` on pin or HUD delete action).
    pub fn remove_pin(&mut self, name: &str) -> bool {
        let norm = normalize_sigil_name(name);
        let before = self.pins.len();
        self.pins.retain(|p| p.name != name && p.name != norm);
        let removed = self.pins.len() != before;
        if removed {
            if self
                .selected_pin
                .as_deref()
                .is_some_and(|s| s == name || s == norm)
            {
                self.selected_pin = None;
                self.selected_entity = None;
            }
            if self
                .renaming_pin
                .as_deref()
                .is_some_and(|s| s == name || s == norm)
            {
                self.renaming_pin = None;
                self.rename_draft.clear();
            }
        }
        removed
    }

    /// Clear all placed `@pin`s (`Right-Click` / `Clear Pins` button, `DIR-4`).
    pub fn clear_pins(&mut self) {
        self.pins.clear();
        self.selected_pin = None;
        self.selected_entity = None;
        self.renaming_pin = None;
        self.rename_draft.clear();
    }

    /// Start painting a `@zone` volume at `anchor` (`DIR-4`).
    pub fn begin_zone_drag(&mut self, anchor: WorldPos3d) {
        self.active_zone_drag = Some(ZoneDrag {
            anchor,
            current: anchor,
        });
    }

    /// Update the active `@zone` drag endpoint.
    pub fn update_zone_drag(&mut self, current: WorldPos3d) {
        if let Some(drag) = &mut self.active_zone_drag {
            drag.current = current;
        }
    }

    /// Finish the active `@zone` drag and push `@zone_N` (`DIR-4`).
    pub fn finish_zone_drag(&mut self, cylinder: bool, chunk_size: f32) -> Option<SpatialZone> {
        let drag = self.active_zone_drag.take()?;
        let idx = self.next_zone_index;
        self.next_zone_index += 1;
        let zone = drag.preview_zone(format!("@zone_{idx}"), cylinder, chunk_size);
        self.zones.push(zone.clone());
        Some(zone)
    }

    /// Cancel an in-progress `@zone` drag without creating a zone.
    pub fn cancel_zone_drag(&mut self) {
        self.active_zone_drag = None;
    }

    pub fn remove_zone(&mut self, name: &str) -> bool {
        let norm = normalize_sigil_name(name);
        let before = self.zones.len();
        self.zones.retain(|z| z.name != name && z.name != norm);
        self.zones.len() != before
    }

    pub fn clear_zones(&mut self) {
        self.zones.clear();
        self.active_zone_drag = None;
    }

    /// Adjust an existing `@zone`'s horizontal radius/width and vertical half-height (`DIR-4` handles).
    pub fn adjust_zone_extents(
        &mut self,
        name: &str,
        delta_radius: f32,
        delta_half_height: f32,
    ) -> bool {
        let norm = normalize_sigil_name(name);
        let Some(zone) = self
            .zones
            .iter_mut()
            .find(|z| z.name == name || z.name == norm)
        else {
            return false;
        };
        if delta_radius.is_finite() && delta_radius != 0.0 {
            zone.half_extents.x = (zone.half_extents.x + delta_radius).clamp(0.25, 512.0);
            zone.half_extents.z = (zone.half_extents.z + delta_radius).clamp(0.25, 512.0);
        }
        if delta_half_height.is_finite() && delta_half_height != 0.0 {
            zone.half_extents.y = (zone.half_extents.y + delta_half_height).clamp(0.25, 512.0);
        }
        true
    }
}

/// Exact double-precision global position in metres (`DVec3` array) from chunk + local (`DIR-4`).
#[must_use]
pub fn compute_global_pos(pos: WorldPos3d, chunk_size: f32) -> [f64; 3] {
    let cs = f64::from(chunk_size);
    [
        f64::from(pos.chunk.x) * cs + f64::from(pos.local.x),
        f64::from(pos.chunk.y) * cs + f64::from(pos.local.y),
        f64::from(pos.chunk.z) * cs + f64::from(pos.local.z),
    ]
}

fn normalize_sigil_name(name: &str) -> String {
    let trimmed = name.trim().trim_start_matches('@');
    format!("@{trimmed}")
}
