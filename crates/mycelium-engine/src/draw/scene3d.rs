//! Extract the presentation from local simulation values. GPU resources stay
//! in the client and never enter a snapshot or a replicated component.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use mycelium_client::{
    Camera3d, Ctx, Environment3d, Frame, Light, LightShape, Mat4, MaterialOverride3d, Mesh3d,
    MeshInstance3d, ParticleEmitter3d, Quat, Resolution3d, SmaaQuality, Sun3d, Vec3,
    srgb_to_linear,
};
use mycelium_core::{Component, ContentSource, Diagnostic, EntityId, Value, World};

use super::pose3d::{Posed, RigInfo};
use super::{Drawing, number, text, visible};

#[derive(Clone, Copy)]
pub(super) struct Local {
    position: Vec3,
    rotation: Quat,
    scale: Vec3,
}

impl Drawing {
    pub(super) fn local3d(&self, world: &World, id: EntityId, alpha: f32) -> Option<Local> {
        let t = world.transform3d(id)?;
        let current = Local {
            position: t.position,
            rotation: t.orientation(),
            scale: t.scale,
        };
        let Some(before) = self.previous.locals.get(&id).filter(|_| alpha < 1.0) else {
            return Some(current);
        };
        Some(Local {
            position: before.position.lerp(current.position, alpha),
            rotation: before.rotation.slerp(current.rotation, alpha),
            scale: before.scale.lerp(current.scale, alpha),
        })
    }

    /// Compose each interpolated local pose once, even when several meshes,
    /// the camera and a light ride on the same moving parent.
    fn placed3d(&self, world: &World, id: EntityId, alpha: f32, placed: &mut Placed3d) -> Mat4 {
        let Placed3d {
            matrices: placed,
            posed,
        } = placed;
        let mut chain = Vec::new();
        let mut next = Some(id);
        let mut matrix = Mat4::IDENTITY;
        while let Some(ancestor) = next {
            if let Some(known) = placed.get(&ancestor) {
                matrix = *known;
                break;
            }
            chain.push(ancestor);
            next = world.parent(ancestor);
        }
        for ancestor in chain.into_iter().rev() {
            // A bone attachment's offset is in its bone's space.
            if let Some(bone) = world
                .field(ancestor, "bone3d", "bone")
                .and_then(Value::as_str)
                && let Some(posed) = world.parent(ancestor).and_then(|parent| posed.get(&parent))
                && let Some(node) = posed.info.node(bone)
            {
                matrix *= posed.globals[node];
            }
            if let Some(t) = self.local3d(world, ancestor, alpha) {
                matrix *= Mat4::from_scale_rotation_translation(t.scale, t.rotation, t.position);
            }
            placed.insert(ancestor, matrix);
        }
        matrix
    }

    pub(super) fn draw3d(
        &mut self,
        world: &World,
        frame: &mut Frame,
        alpha: f32,
        reports: &mut Vec<Diagnostic>,
    ) {
        let Some(camera) = world.active_camera3d() else {
            return;
        };
        if let Some(id) = world.entities_with(&["graphics3d"]).next() {
            let graphics = world.component(id, "graphics3d").expect("settings entity");
            frame.scene3d.resolution = match text(&graphics, "resolution") {
                "canvas" => Resolution3d::Canvas,
                "720p" => Resolution3d::Hd,
                "1080p" => Resolution3d::FullHd,
                "native" => Resolution3d::Native,
                unknown => {
                    self.once(reports, &format!("graphics3d.resolution={unknown}"), || {
                        format!(
                            "entity {id}: unknown graphics3d.resolution `{unknown}`; using canvas"
                        )
                    });
                    Resolution3d::Canvas
                }
            };
            frame.scene3d.smaa = match text(&graphics, "smaa") {
                "off" => None,
                "low" => Some(SmaaQuality::Low),
                "medium" => Some(SmaaQuality::Medium),
                "high" => Some(SmaaQuality::High),
                "ultra" => Some(SmaaQuality::Ultra),
                unknown => {
                    self.once(reports, &format!("graphics3d.smaa={unknown}"), || {
                        format!("entity {id}: unknown graphics3d.smaa `{unknown}`; using off")
                    });
                    None
                }
            };
        }
        let (posed, mut deformations) = self.pose_models(world, alpha, reports);
        self.report_unplaced_bones(world, &posed, reports);
        let mut placed = Placed3d {
            matrices: HashMap::new(),
            posed,
        };
        let component = world.component(camera, "camera3d").expect("active camera");
        let mut fov = number(&component, "fov_y").to_radians();
        if !(fov > 0.0 && fov < std::f32::consts::PI) {
            self.once(reports, "camera3d.fov_y", || {
                format!(
                    "entity {camera}: camera3d.fov_y must be between 0 and 180 degrees; using 60"
                )
            });
            fov = 60.0_f32.to_radians();
        }
        frame.scene3d.camera = Some(Camera3d {
            world: self.placed3d(world, camera, alpha, &mut placed),
            fov_y: fov,
            near: 0.1,
        });
        for id in world.entities_with(&["mesh3d"]) {
            if !world.effective_visible(id) {
                continue;
            }
            let component = world.component(id, "mesh3d").expect("mesh entity");
            if !visible(&component) {
                continue;
            }
            let path = text(&component, "model");
            let mesh = if path.is_empty() {
                let Some(color) = self.color(id, "mesh3d", &component, reports) else {
                    continue;
                };
                match text(&component, "shape") {
                    "box" => Mesh3d::Box(color),
                    "sphere" => Mesh3d::Sphere(color),
                    unknown => {
                        self.once(reports, &format!("mesh3d.shape={unknown}"), || {
                            format!("entity {id}: mesh3d.shape `{unknown}` must be box or sphere")
                        });
                        continue;
                    }
                }
            } else {
                Mesh3d::Model(path.to_owned())
            };
            let material_override = self.material_override(world, id, reports);
            frame.scene3d.meshes.push(MeshInstance3d {
                entity: id.0,
                world: self.placed3d(world, id, alpha, &mut placed),
                mesh,
                deformation: deformations.remove(&id),
                material_override,
            });
        }
        self.draw_particles(world, frame, alpha, &mut placed, reports);
        self.draw_lighting(world, frame, alpha, &mut placed, reports);
    }

    fn material_override(
        &mut self,
        world: &World,
        id: EntityId,
        reports: &mut Vec<Diagnostic>,
    ) -> Option<MaterialOverride3d> {
        let ov = world.component(id, "material_override")?;
        if ov.get("enabled").and_then(Value::as_bool) == Some(false) {
            return None;
        }
        let tint_str = text(&ov, "tint");
        let tint = match super::parse_color(tint_str) {
            Some([r, g, b, _]) => [r, g, b].map(srgb_to_linear),
            None => {
                self.once(
                    reports,
                    &format!("material_override.tint={tint_str}"),
                    || {
                        format!(
                            "entity {id}: material_override.tint `{tint_str}` is not #rrggbb or #rrggbbaa"
                        )
                    },
                );
                [1.0; 3]
            }
        };
        let alpha_raw = number(&ov, "alpha");
        let alpha = if alpha_raw.is_finite() {
            alpha_raw.clamp(0.0, 1.0)
        } else {
            self.once(reports, "material_override.alpha", || {
                format!("entity {id}: material_override.alpha must be finite")
            });
            1.0
        };
        let emissive_str = text(&ov, "emissive");
        let emissive_rgb = match super::parse_color(emissive_str) {
            Some([r, g, b, _]) => [r, g, b].map(srgb_to_linear),
            None => {
                self.once(
                    reports,
                    &format!("material_override.emissive={emissive_str}"),
                    || {
                        format!(
                            "entity {id}: material_override.emissive `{emissive_str}` is not #rrggbb or #rrggbbaa"
                        )
                    },
                );
                [0.0; 3]
            }
        };
        let strength_raw = number(&ov, "emissive_strength");
        let strength = if strength_raw.is_finite() {
            strength_raw.max(0.0)
        } else {
            self.once(reports, "material_override.emissive_strength", || {
                format!("entity {id}: material_override.emissive_strength must be finite")
            });
            0.0
        };
        let emissive = emissive_rgb.map(|c| c * strength);
        Some(MaterialOverride3d {
            tint,
            alpha,
            emissive,
        })
    }

    fn draw_particles(
        &mut self,
        world: &World,
        frame: &mut Frame,
        alpha: f32,
        placed: &mut Placed3d,
        reports: &mut Vec<Diagnostic>,
    ) {
        for id in world.entities_with(&["particles3d"]) {
            let component = world
                .component(id, "particles3d")
                .expect("particles3d entity");
            let color_start = self.particle_color(id, &component, "color_start", reports);
            let color_end = self.particle_color(id, &component, "color_end", reports);
            let rate = nonneg_finite(number(&component, "rate"));
            let burst = component
                .get("burst")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .clamp(0, i64::from(u32::MAX)) as u32;
            let lifetime = nonneg_finite(number(&component, "lifetime"));
            let speed_raw = number(&component, "speed");
            let speed = if speed_raw.is_finite() {
                speed_raw
            } else {
                0.0
            };
            let spread_raw = number(&component, "spread");
            let spread = if spread_raw.is_finite() {
                spread_raw.clamp(0.0, 180.0)
            } else {
                0.0
            };
            let (gx, gy, gz) = component
                .get("gravity")
                .and_then(Value::as_vec3)
                .unwrap_or((0.0, -4.0, 0.0));
            let gravity = Vec3::new(gx as f32, gy as f32, gz as f32);
            let gravity = if gravity.is_finite() {
                gravity
            } else {
                Vec3::ZERO
            };
            let size_start = nonneg_finite(number(&component, "size_start"));
            let size_end = nonneg_finite(number(&component, "size_end"));
            let emissive = nonneg_finite(number(&component, "emissive"));
            let active = world.effective_enabled(id)
                && component.get("active").and_then(Value::as_bool) != Some(false);
            let is_visible = world.effective_visible(id) && visible(&component);
            frame.scene3d.particles.push(ParticleEmitter3d {
                entity: id.0,
                world: self.placed3d(world, id, alpha, placed),
                rate,
                burst,
                lifetime,
                speed,
                spread,
                gravity,
                size_start,
                size_end,
                color_start,
                color_end,
                emissive,
                active,
                visible: is_visible,
            });
        }
    }

    fn particle_color(
        &mut self,
        id: EntityId,
        component: &Component<'_>,
        field: &str,
        reports: &mut Vec<Diagnostic>,
    ) -> [f32; 4] {
        let value = text(component, field);
        if let Some([r, g, b, a]) = super::parse_color(value) {
            return [srgb_to_linear(r), srgb_to_linear(g), srgb_to_linear(b), a];
        }
        self.once(reports, &format!("particles3d.{field}={value}"), || {
            format!("entity {id}: particles3d.{field} `{value}` is not #rrggbb or #rrggbbaa")
        });
        [1.0; 4]
    }

    fn draw_lighting(
        &mut self,
        world: &World,
        frame: &mut Frame,
        alpha: f32,
        placed: &mut Placed3d,
        reports: &mut Vec<Diagnostic>,
    ) {
        if let Some(id) = world.entities_with(&["environment3d"]).next() {
            let env = world
                .component(id, "environment3d")
                .expect("environment entity");
            frame.scene3d.environment = Some(Environment3d {
                sky_color: self.environment_color(id, &env, "sky_color", reports),
                ground_color: self.environment_color(id, &env, "ground_color", reports),
                fog_color: self.environment_color(id, &env, "fog_color", reports),
                ambient: number(&env, "ambient").max(0.),
                fog_density: number(&env, "fog_density").max(0.),
                bloom: number(&env, "bloom").clamp(0., 1.),
            });
        }
        for id in world.entities_with(&["directional_light3d"]) {
            if !world.effective_visible(id) {
                continue;
            }
            let component = world
                .component(id, "directional_light3d")
                .expect("light entity");
            if !visible(&component) {
                continue;
            }
            let Some([r, g, b, _]) = self.color(id, "directional_light3d", &component, reports)
            else {
                continue;
            };
            let illuminance = number(&component, "illuminance");
            if !illuminance.is_finite() || illuminance < 0.0 {
                self.once(reports, "directional_light3d.illuminance", || {
                    format!("entity {id}: directional_light3d.illuminance must be finite and nonnegative")
                });
                continue;
            }
            let matrix = self.placed3d(world, id, alpha, placed);
            let Some(direction) = matrix.transform_vector3(Vec3::NEG_Z).try_normalize() else {
                continue;
            };
            frame.scene3d.lights.push(Sun3d {
                direction,
                color: [r, g, b],
                illuminance,
                shadow_distance: number(&component, "shadow_distance").max(0.),
            });
        }
        for id in world.entities_with(&["light3d"]) {
            if !world.effective_visible(id) {
                continue;
            }
            let component = world.component(id, "light3d").expect("light entity");
            if !visible(&component) {
                continue;
            }
            if number(&component, "intensity") == 0. {
                continue;
            }
            let Some([r, g, b, _]) = self.color(id, "light3d", &component, reports) else {
                continue;
            };
            let matrix = self.placed3d(world, id, alpha, placed);
            match local_light(&component, matrix, [r, g, b].map(srgb_to_linear)) {
                Ok(light) => frame.scene3d.local_lights.push((id.0, light)),
                Err(problem) => self.once(reports, &format!("light3d {id} {problem}"), || {
                    format!("entity {id} light3d: {problem}")
                }),
            }
        }
    }

    fn environment_color(
        &mut self,
        id: EntityId,
        component: &Component,
        field: &str,
        reports: &mut Vec<Diagnostic>,
    ) -> [f32; 3] {
        if let Some([r, g, b, _]) = super::parse_color(text(component, field)) {
            return [r, g, b];
        }
        self.once(reports, &format!("environment3d.{field}"), || {
            format!("entity {id}: environment3d.{field} must be a hex color")
        });
        [1.; 3]
    }
}

/// Composed placements for one frame, and the posed models bones attach to.
pub(super) struct Placed3d {
    matrices: HashMap<EntityId, Mat4>,
    posed: HashMap<EntityId, Posed>,
}

impl Drawing {
    fn report_unplaced_bones(
        &mut self,
        world: &World,
        posed: &HashMap<EntityId, Posed>,
        reports: &mut Vec<Diagnostic>,
    ) {
        for id in world.entities_with(&["bone3d"]) {
            let bone = world
                .field(id, "bone3d", "bone")
                .and_then(Value::as_str)
                .unwrap_or("");
            let Some(posed) = world.parent(id).and_then(|parent| posed.get(&parent)) else {
                continue;
            };
            if posed.info.node(bone).is_none() {
                self.once(reports, &format!("bone3d {id} {bone}"), || {
                    format!("entity {id}: bone3d.bone `{bone}` is not a bone of the parent's model")
                });
            }
        }
    }
}

fn nonneg_finite(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

fn local_light(
    component: &Component,
    matrix: Mat4,
    color: [f32; 3],
) -> Result<Light, &'static str> {
    let intensity = number(component, "intensity");
    let range = number(component, "range");
    let radius = number(component, "radius");
    let fog_energy = number(component, "fog_energy");
    let position = matrix.transform_point3(Vec3::ZERO);
    if !position.is_finite()
        || ![intensity, range, radius, fog_energy]
            .into_iter()
            .all(f32::is_finite)
        || intensity < 0.
        || range <= 0.
        || radius < 0.
        || fog_energy < 0.
    {
        return Err(
            "expected a finite position, positive range, and nonnegative intensity, radius and fog energy",
        );
    }
    let shape = match text(component, "shape") {
        "point" => LightShape::Point { radius },
        "spot" => {
            let inner_angle = number(component, "inner_angle").to_radians();
            let outer_angle = number(component, "outer_angle").to_radians();
            let direction = matrix
                .transform_vector3(Vec3::NEG_Z)
                .try_normalize()
                .ok_or("spotlight needs a nonzero direction")?;
            if !(0. <= inner_angle
                && inner_angle <= outer_angle
                && outer_angle < std::f32::consts::FRAC_PI_2)
            {
                return Err("spotlight needs 0 <= inner_angle <= outer_angle < 90 degrees");
            }
            LightShape::Spot {
                direction,
                inner_angle,
                outer_angle,
                radius,
            }
        }
        _ => return Err("shape must be point or spot"),
    };
    Ok(Light {
        position,
        color,
        intensity,
        range,
        shape,
        fog_energy,
        casts_shadow: component.get("casts_shadow").and_then(Value::as_bool) == Some(true),
        ..Default::default()
    })
}

#[derive(Default)]
pub(crate) struct Models {
    paths: HashMap<String, Load>,
    /// The rigs of loaded models that deform.
    rigs: HashMap<String, Arc<RigInfo>>,
}

enum Load {
    #[cfg(feature = "editor")]
    Dirty,
    Pending,
    Finished,
}

impl Models {
    pub(super) fn rig(&self, path: &str) -> Option<Arc<RigInfo>> {
        self.rigs.get(path).cloned()
    }

    #[cfg(feature = "editor")]
    pub(crate) fn invalidate(&mut self, path: &str) {
        if let Some(state) = self.paths.get_mut(path) {
            *state = Load::Dirty;
        }
    }

    #[cfg(all(feature = "editor", target_arch = "wasm32"))]
    pub(crate) fn loading(&self) -> bool {
        self.paths
            .values()
            .any(|state| matches!(state, Load::Pending))
    }

    pub(crate) fn load(
        &mut self,
        world: &World,
        source: &dyn ContentSource,
        ctx: &mut Ctx<'_>,
    ) -> Vec<(String, Result<(), String>)> {
        let mut updates = Vec::new();
        if ctx.canvas().is_none() {
            return updates;
        }
        let referenced: HashSet<&str> = world
            .entities_with(&["mesh3d"])
            .filter_map(|id| world.field(id, "mesh3d", "model")?.as_str())
            .filter(|path| !path.is_empty())
            .collect();
        self.rigs
            .retain(|path, _| referenced.contains(path.as_str()));
        self.paths.retain(|path, _| {
            let keep = referenced.contains(path.as_str());
            if !keep {
                ctx.unload_model(path);
                // The inspector should only show failures for live references.
                updates.push((path.clone(), Ok(())));
            }
            keep
        });
        for path in referenced {
            if matches!(self.paths.get(path), Some(Load::Pending | Load::Finished)) {
                continue;
            }
            // The watcher and bundle both use slash-separated, game-relative
            // paths. Read exactly the path that a future edit will invalidate.
            let bytes = if path.contains(['\\', ':'])
                || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            {
                Err(
                    "mesh3d.model must be a slash-separated path relative to the game directory"
                        .to_owned(),
                )
            } else {
                source.read(path)
            };
            let result =
                bytes.and_then(|bytes| ctx.load_model(path, bytes).map_err(|e| e.to_string()));
            let state = match result {
                Ok(()) => Load::Pending,
                Err(error) => {
                    ctx.cancel_model_load(path);
                    updates.push((path.to_owned(), Err(error)));
                    Load::Finished
                }
            };
            self.paths.insert(path.to_owned(), state);
        }
        for (path, result) in ctx.model_updates() {
            if let Some(state @ Load::Pending) = self.paths.get_mut(&path) {
                *state = Load::Finished;
                // A failed replacement keeps the last good model and its rig.
                if result.is_ok() {
                    match ctx.model_rig(&path).and_then(RigInfo::new) {
                        Some(info) => self.rigs.insert(path.clone(), Arc::new(info)),
                        None => self.rigs.remove(&path),
                    };
                }
                updates.push((path, result));
            }
        }
        updates
    }
}
