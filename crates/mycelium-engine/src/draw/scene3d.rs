//! Extract the presentation from local simulation values. GPU resources stay
//! in the client and never enter a snapshot or a replicated component.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use mycelium_client::{
    AgxLook, AmbientOcclusionQuality, AnisotropicFiltering, Antialiasing, AutoExposure,
    BackdropMode3d, Bloom, Camera3d, ColorGrading, ColorGradingGlobal, ColorGradingSection,
    ContactShadows, Ctx, DepthOfField, DepthOfFieldParameters, DynamicGiQuality, DynamicGiVolume,
    Environment3d, EnvironmentLight, Exposure, FogQuality, FogVolume, Frame, FrameRate, FsrQuality,
    Light, LightShape, LiveSpecularProbe, LocalExposure, Mat4, MaterialOverride3d, Mesh3d,
    MeshInstance3d, Mist, Mobility, MotionBlur, MotionBlurParameters, ParticleEmitter3d,
    PlanarReflections, PlanarReflector, PlanarReflector3d, Projection3d, Quat,
    RayTracedShadowQuality, ReflectionMethod, ReflectionProbe3d, ReflectionProbeRefresh,
    RenderPreset, Resolution3d, ScreenSpaceIndirect, ScreenSpaceReflections, ShadowQuality,
    Sharpening, Sky, SkyMode3d, SmaaQuality, SoftShadows, SpecularProbeBox, Sun3d, ToneMapping,
    Upscaling, Vec3, WorldSpaceReflections, default_graphics_settings, srgb_to_linear,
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
        self.draw_graphics_settings(world, frame, reports);

        let (posed, mut deformations) = self.pose_models(world, alpha, reports);
        self.report_unplaced_bones(world, &posed, reports);
        let mut placed = Placed3d {
            matrices: HashMap::new(),
            posed,
        };
        self.draw_camera(world, camera, frame, alpha, &mut placed, reports);
        self.draw_meshes(world, frame, alpha, &mut placed, &mut deformations, reports);
        self.draw_particles(world, frame, alpha, &mut placed, reports);
        self.draw_lighting(world, frame, alpha, &mut placed, reports);
        self.draw_volumes_and_probes(world, frame, alpha, &mut placed, reports);
    }

    fn draw_graphics_settings(
        &mut self,
        world: &World,
        frame: &mut Frame,
        reports: &mut Vec<Diagnostic>,
    ) {
        let Some(id) = world.entities_with(&["graphics3d"]).next() else {
            return;
        };
        let g = world.component(id, "graphics3d").expect("settings entity");
        let mut settings = default_graphics_settings();

        settings.preset = match text(&g, "preset") {
            "low" => RenderPreset::Low,
            "high" => RenderPreset::High,
            unknown => {
                self.once(reports, &format!("graphics3d.preset={unknown}"), || {
                    format!("entity {id}: unknown graphics3d.preset `{unknown}`; using low")
                });
                RenderPreset::Low
            }
        };

        frame.scene3d.resolution = match text(&g, "resolution") {
            "canvas" => Resolution3d::Canvas,
            "preset" => Resolution3d::Preset,
            "720p" => Resolution3d::Hd,
            "1080p" => Resolution3d::FullHd,
            "native" => Resolution3d::Native,
            "three_quarter" => Resolution3d::ThreeQuarter,
            "half" => Resolution3d::Half,
            unknown => {
                self.once(reports, &format!("graphics3d.resolution={unknown}"), || {
                    format!("entity {id}: unknown graphics3d.resolution `{unknown}`; using canvas")
                });
                Resolution3d::Canvas
            }
        };

        settings.upscaling = match text(&g, "upscaling") {
            "off" => Upscaling::Off,
            "on" => Upscaling::On,
            unknown => {
                self.once(reports, &format!("graphics3d.upscaling={unknown}"), || {
                    format!("entity {id}: unknown graphics3d.upscaling `{unknown}`; using off")
                });
                Upscaling::Off
            }
        };

        // Parse legacy `smaa` first for full backward compatibility.
        let legacy_smaa = match text(&g, "smaa") {
            "off" | "" => None,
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

        let explicit_smaa_quality =
            match text(&g, "smaa_quality") {
                "" | "off" => None,
                "low" => Some(SmaaQuality::Low),
                "medium" => Some(SmaaQuality::Medium),
                "high" => Some(SmaaQuality::High),
                "ultra" => Some(SmaaQuality::Ultra),
                unknown => {
                    self.once(reports, &format!("graphics3d.smaa_quality={unknown}"), || {
                    format!(
                        "entity {id}: unknown graphics3d.smaa_quality `{unknown}`; using medium"
                    )
                });
                    None
                }
            };
        settings.smaa_quality = explicit_smaa_quality
            .or(legacy_smaa)
            .unwrap_or(SmaaQuality::Medium);

        settings.antialiasing =
            match text(&g, "antialiasing") {
                "" => match legacy_smaa {
                    Some(_) => Antialiasing::Smaa,
                    None => Antialiasing::Off,
                },
                "preset" => Antialiasing::Preset,
                "off" => Antialiasing::Off,
                "smaa" => Antialiasing::Smaa,
                "taa" => Antialiasing::Taa,
                "fsr2" => Antialiasing::Fsr2,
                "fsr3" => Antialiasing::Fsr3,
                unknown => {
                    self.once(reports, &format!("graphics3d.antialiasing={unknown}"), || {
                    format!(
                        "entity {id}: unknown graphics3d.antialiasing `{unknown}`; using off"
                    )
                });
                    Antialiasing::Off
                }
            };

        settings.fsr_quality =
            match text(&g, "fsr_quality") {
                "native_aa" => FsrQuality::NativeAa,
                "quality" => FsrQuality::Quality,
                "balanced" => FsrQuality::Balanced,
                "performance" => FsrQuality::Performance,
                "ultra_performance" => FsrQuality::UltraPerformance,
                unknown => {
                    self.once(reports, &format!("graphics3d.fsr_quality={unknown}"), || {
                    format!(
                        "entity {id}: unknown graphics3d.fsr_quality `{unknown}`; using quality"
                    )
                });
                    FsrQuality::Quality
                }
            };

        settings.sharpening = match text(&g, "sharpening") {
            "preset" => Sharpening::Preset,
            "off" => Sharpening::Off,
            "on" => Sharpening::On,
            unknown => {
                self.once(reports, &format!("graphics3d.sharpening={unknown}"), || {
                    format!("entity {id}: unknown graphics3d.sharpening `{unknown}`; using preset")
                });
                Sharpening::Preset
            }
        };

        let sharpness = number(&g, "sharpness");
        settings.sharpness = if sharpness.is_nan() {
            0.0
        } else {
            sharpness.clamp(0.0, 1.0)
        };

        settings.anisotropic_filtering = match text(&g, "anisotropic_filtering") {
            "off" => AnisotropicFiltering::Off,
            "2x" => AnisotropicFiltering::X2,
            "4x" => AnisotropicFiltering::X4,
            "8x" => AnisotropicFiltering::X8,
            "16x" => AnisotropicFiltering::X16,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.anisotropic_filtering={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.anisotropic_filtering `{unknown}`; using 8x"
                        )
                    },
                );
                AnisotropicFiltering::X8
            }
        };

        settings.bloom = match text(&g, "bloom") {
            "preset" => Bloom::Preset,
            "off" => Bloom::Off,
            "on" => Bloom::On,
            unknown => {
                self.once(reports, &format!("graphics3d.bloom={unknown}"), || {
                    format!("entity {id}: unknown graphics3d.bloom `{unknown}`; using preset")
                });
                Bloom::Preset
            }
        };

        settings.tone_mapping = match text(&g, "tone_mapping") {
            "khronos_pbr_neutral" => ToneMapping::KhronosPbrNeutral,
            "aces_filmic" => ToneMapping::AcesFilmic,
            "agx" => ToneMapping::Agx,
            unknown => {
                self.once(reports, &format!("graphics3d.tone_mapping={unknown}"), || {
                    format!(
                        "entity {id}: unknown graphics3d.tone_mapping `{unknown}`; using khronos_pbr_neutral"
                    )
                });
                ToneMapping::KhronosPbrNeutral
            }
        };

        settings.shadow_quality = match text(&g, "shadow_quality") {
            "low" => ShadowQuality::Low,
            "high" => ShadowQuality::High,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.shadow_quality={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.shadow_quality `{unknown}`; using high"
                        )
                    },
                );
                ShadowQuality::High
            }
        };

        settings.soft_shadows =
            match text(&g, "soft_shadows") {
                "preset" => SoftShadows::Preset,
                "off" => SoftShadows::Off,
                "on" => SoftShadows::On,
                unknown => {
                    self.once(reports, &format!("graphics3d.soft_shadows={unknown}"), || {
                    format!(
                        "entity {id}: unknown graphics3d.soft_shadows `{unknown}`; using preset"
                    )
                });
                    SoftShadows::Preset
                }
            };

        settings.ambient_occlusion = match text(&g, "ambient_occlusion") {
            "off" => AmbientOcclusionQuality::Off,
            "low" => AmbientOcclusionQuality::Low,
            "medium" => AmbientOcclusionQuality::Medium,
            "high" => AmbientOcclusionQuality::High,
            "ultra" => AmbientOcclusionQuality::Ultra,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.ambient_occlusion={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.ambient_occlusion `{unknown}`; using off"
                        )
                    },
                );
                AmbientOcclusionQuality::Off
            }
        };

        settings.screen_space_indirect = match text(&g, "screen_space_indirect") {
            "off" => ScreenSpaceIndirect::Off,
            "low" => ScreenSpaceIndirect::Low,
            "high" => ScreenSpaceIndirect::High,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.screen_space_indirect={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.screen_space_indirect `{unknown}`; using off"
                        )
                    },
                );
                ScreenSpaceIndirect::Off
            }
        };

        settings.screen_space_reflections = match text(&g, "screen_space_reflections") {
            "off" => ScreenSpaceReflections::Off,
            "half" => ScreenSpaceReflections::Half,
            "full" => ScreenSpaceReflections::Full,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.screen_space_reflections={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.screen_space_reflections `{unknown}`; using off"
                        )
                    },
                );
                ScreenSpaceReflections::Off
            }
        };

        settings.reflection_method = match text(&g, "reflection_method") {
            "crystal" => ReflectionMethod::Crystal,
            "velvet" => ReflectionMethod::Velvet,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.reflection_method={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.reflection_method `{unknown}`; using crystal"
                        )
                    },
                );
                ReflectionMethod::Crystal
            }
        };

        settings.world_space_reflections = match text(&g, "world_space_reflections") {
            "off" => WorldSpaceReflections::Off,
            "moving" => WorldSpaceReflections::Moving,
            "all" => WorldSpaceReflections::All,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.world_space_reflections={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.world_space_reflections `{unknown}`; using off"
                        )
                    },
                );
                WorldSpaceReflections::Off
            }
        };

        settings.planar_reflections = match text(&g, "planar_reflections") {
            "off" => PlanarReflections::Off,
            "quarter" => PlanarReflections::Quarter,
            "half" => PlanarReflections::Half,
            "full" => PlanarReflections::Full,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.planar_reflections={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.planar_reflections `{unknown}`; using half"
                        )
                    },
                );
                PlanarReflections::Half
            }
        };

        settings.hardware_ray_tracing = flag(&g, "hardware_ray_tracing", false);
        settings.ray_traced_shadows = flag(&g, "ray_traced_shadows", false);

        settings.ray_traced_shadow_quality = match text(&g, "ray_traced_shadow_quality") {
            "preset" => RayTracedShadowQuality::Preset,
            "low" => RayTracedShadowQuality::Low,
            "high" => RayTracedShadowQuality::High,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.ray_traced_shadow_quality={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.ray_traced_shadow_quality `{unknown}`; using preset"
                        )
                    },
                );
                RayTracedShadowQuality::Preset
            }
        };

        settings.contact_shadows = match text(&g, "contact_shadows") {
            "off" => ContactShadows::Off,
            "short" => ContactShadows::Short,
            "medium" => ContactShadows::Medium,
            "long" => ContactShadows::Long,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.contact_shadows={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.contact_shadows `{unknown}`; using off"
                        )
                    },
                );
                ContactShadows::Off
            }
        };

        settings.occlusion_culling = flag(&g, "occlusion_culling", false);
        settings.atmosphere = flag(&g, "atmosphere", true);

        settings.fog_quality =
            match text(&g, "fog_quality") {
                "low" => FogQuality::Low,
                "high" => FogQuality::High,
                unknown => {
                    self.once(reports, &format!("graphics3d.fog_quality={unknown}"), || {
                    format!("entity {id}: unknown graphics3d.fog_quality `{unknown}`; using high")
                });
                    FogQuality::High
                }
            };

        settings.dynamic_gi = match text(&g, "dynamic_gi") {
            "off" => DynamicGiQuality::Off,
            "low" => DynamicGiQuality::Low,
            "high" => DynamicGiQuality::High,
            unknown => {
                self.once(reports, &format!("graphics3d.dynamic_gi={unknown}"), || {
                    format!("entity {id}: unknown graphics3d.dynamic_gi `{unknown}`; using high")
                });
                DynamicGiQuality::High
            }
        };

        settings.fog_filter = flag(&g, "fog_filter", true);
        settings.volume_paths = flag(&g, "volume_paths", true);
        settings.heat_distortion = flag(&g, "heat_distortion", false);

        settings.depth_of_field = match text(&g, "depth_of_field") {
            "off" => DepthOfField::Off,
            "low" => DepthOfField::Low,
            "medium" => DepthOfField::Medium,
            "high" => DepthOfField::High,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.depth_of_field={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.depth_of_field `{unknown}`; using off"
                        )
                    },
                );
                DepthOfField::Off
            }
        };

        settings.motion_blur = match text(&g, "motion_blur") {
            "off" => MotionBlur::Off,
            "reduced" => MotionBlur::Reduced,
            "full" => MotionBlur::Full,
            unknown => {
                self.once(
                    reports,
                    &format!("graphics3d.motion_blur={unknown}"),
                    || {
                        format!(
                            "entity {id}: unknown graphics3d.motion_blur `{unknown}`; using off"
                        )
                    },
                );
                MotionBlur::Off
            }
        };

        frame.scene3d.frame_rate = match text(&g, "frame_rate") {
            "display" => FrameRate::Display,
            "60" => FrameRate::Fps60,
            "90" => FrameRate::Fps90,
            "120" => FrameRate::Fps120,
            "144" => FrameRate::Fps144,
            "240" => FrameRate::Fps240,
            unknown => {
                self.once(reports, &format!("graphics3d.frame_rate={unknown}"), || {
                    format!("entity {id}: unknown graphics3d.frame_rate `{unknown}`; using display")
                });
                FrameRate::Display
            }
        };

        frame.scene3d.settings = settings;
    }

    fn draw_camera(
        &mut self,
        world: &World,
        camera: EntityId,
        frame: &mut Frame,
        alpha: f32,
        placed: &mut Placed3d,
        reports: &mut Vec<Diagnostic>,
    ) {
        let component = world.component(camera, "camera3d").expect("active camera");
        let projection = match text(&component, "projection") {
            "perspective" => Projection3d::Perspective,
            "orthographic" => Projection3d::Orthographic,
            unknown => {
                self.once(reports, &format!("camera3d.projection={unknown}"), || {
                    format!(
                        "entity {camera}: unknown camera3d.projection `{unknown}`; using perspective"
                    )
                });
                Projection3d::Perspective
            }
        };
        let mut fov = number(&component, "fov_y").to_radians();
        if !(fov > 0.0 && fov < std::f32::consts::PI) {
            self.once(reports, "camera3d.fov_y", || {
                format!(
                    "entity {camera}: camera3d.fov_y must be between 0 and 180 degrees; using 60"
                )
            });
            fov = 60.0_f32.to_radians();
        }
        let mut near = number(&component, "near");
        if !(near.is_finite() && near > 0.0) {
            self.once(reports, "camera3d.near", || {
                format!("entity {camera}: camera3d.near must be positive; using 0.1")
            });
            near = 0.1;
        }
        let mut far = number(&component, "far");
        if !(far.is_finite() && far > near) {
            far = (near + 1000.0).max(1000.0);
        }
        let mut ortho_height = number(&component, "ortho_height");
        if !(ortho_height.is_finite() && ortho_height > 0.0) {
            ortho_height = 10.0;
        }
        let visibility_mask = component
            .get("visibility_mask")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .clamp(0, i64::from(u32::MAX)) as u32;
        frame.scene3d.camera = Some(Camera3d {
            world: self.placed3d(world, camera, alpha, placed),
            projection,
            fov_y: fov,
            near,
            far,
            ortho_height,
            cut: flag(&component, "cut", false),
            visibility_mask,
            depth_of_field: DepthOfFieldParameters {
                focus_distance: number(&component, "dof_focus_distance"),
                f_number: number(&component, "dof_f_number"),
                sensor_height: number(&component, "dof_sensor_height"),
            },
            motion_blur: MotionBlurParameters {
                shutter_angle: number(&component, "motion_blur_shutter"),
            },
        });
    }

    fn draw_meshes(
        &mut self,
        world: &World,
        frame: &mut Frame,
        alpha: f32,
        placed: &mut Placed3d,
        deformations: &mut HashMap<EntityId, mycelium_client::Deformation3d>,
        reports: &mut Vec<Diagnostic>,
    ) {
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
            let mobility = match text(&component, "mobility") {
                "moving" | "" => Mobility::Moving,
                "static" => Mobility::Static,
                unknown => {
                    self.once(reports, &format!("mesh3d.mobility={unknown}"), || {
                        format!("entity {id}: unknown mesh3d.mobility `{unknown}`; using moving")
                    });
                    Mobility::Moving
                }
            };
            let material_override = self.material_override(world, id, reports);
            frame.scene3d.meshes.push(MeshInstance3d {
                entity: id.0,
                world: self.placed3d(world, id, alpha, placed),
                mesh,
                deformation: deformations.remove(&id),
                material_override,
                casts_shadow: flag(&component, "casts_shadow", true),
                mobility,
                outlined: flag(&component, "outlined", false),
            });
        }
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
            let gravity = vec3_field(&component, "gravity", Vec3::new(0.0, -4.0, 0.0));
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
            let sky_mode = match text(&env, "sky_mode") {
                "color" | "" => SkyMode3d::None,
                "sky" => {
                    let ground_albedo = self
                        .environment_color(id, &env, "sky_ground_albedo", reports)
                        .map(srgb_to_linear);
                    SkyMode3d::Procedural(Sky {
                        ground_height: finite_or(number(&env, "sky_ground_height"), 0.0),
                        rayleigh: nonneg_finite(number(&env, "sky_rayleigh")),
                        mie: nonneg_finite(number(&env, "sky_mie")),
                        ozone: nonneg_finite(number(&env, "sky_ozone")),
                        ground_albedo,
                        sun_disc: nonneg_finite(number(&env, "sky_sun_disc")),
                        aerial_perspective: nonneg_finite(number(&env, "sky_aerial_perspective")),
                    })
                }
                unknown => {
                    self.once(reports, &format!("environment3d.sky_mode={unknown}"), || {
                        format!(
                            "entity {id}: unknown environment3d.sky_mode `{unknown}`; using color"
                        )
                    });
                    SkyMode3d::None
                }
            };
            let backdrop_yaw = finite_or(number(&env, "backdrop_yaw"), 0.0);
            let backdrop_brightness = nonneg_finite(number(&env, "backdrop_brightness"));
            let backdrop_color_str = text(&env, "backdrop_color");
            let backdrop = match text(&env, "backdrop_mode") {
                "" => {
                    if !backdrop_color_str.is_empty() {
                        BackdropMode3d::Color(self.environment_color(
                            id,
                            &env,
                            "backdrop_color",
                            reports,
                        ))
                    } else {
                        BackdropMode3d::Auto
                    }
                }
                "color" => {
                    if !backdrop_color_str.is_empty() {
                        BackdropMode3d::Color(self.environment_color(
                            id,
                            &env,
                            "backdrop_color",
                            reports,
                        ))
                    } else {
                        BackdropMode3d::Color(frame.scene3d.background)
                    }
                }
                "environment" => BackdropMode3d::Environment {
                    yaw: backdrop_yaw,
                    brightness: backdrop_brightness,
                },
                unknown => {
                    self.once(
                        reports,
                        &format!("environment3d.backdrop_mode={unknown}"),
                        || {
                            format!(
                                "entity {id}: unknown environment3d.backdrop_mode `{unknown}`; using auto"
                            )
                        },
                    );
                    BackdropMode3d::Auto
                }
            };
            let agx_look = match text(&env, "agx_look") {
                "none" | "" => AgxLook::None,
                "punchy" => AgxLook::Punchy,
                "golden" => AgxLook::Golden,
                unknown => {
                    self.once(reports, &format!("environment3d.agx_look={unknown}"), || {
                        format!(
                            "entity {id}: unknown environment3d.agx_look `{unknown}`; using none"
                        )
                    });
                    AgxLook::None
                }
            };
            let (drift_x, drift_y) = env
                .get("mist_drift")
                .and_then(Value::as_vec2)
                .unwrap_or((-0.025 / 7.0, 0.035 / 3.0));
            let automatic = flag(&env, "auto_exposure", false).then(|| AutoExposure {
                speed_brighten: nonneg_finite(number(&env, "auto_exposure_speed_brighten")),
                speed_darken: nonneg_finite(number(&env, "auto_exposure_speed_darken")),
                correction_min: finite_or(number(&env, "auto_exposure_min"), f32::MIN),
                correction_max: finite_or(number(&env, "auto_exposure_max"), f32::MAX),
                ..Default::default()
            });
            let outline_visible_color = super::parse_color(text(&env, "outline_visible_color"))
                .unwrap_or([1.0, 1.0, 1.0, 1.0]);
            let outline_hidden_color = super::parse_color(text(&env, "outline_hidden_color"))
                .unwrap_or([1.0, 1.0, 1.0, 0.4]);
            frame.scene3d.environment = Some(Environment3d {
                sky_color: self.environment_color(id, &env, "sky_color", reports),
                ground_color: self.environment_color(id, &env, "ground_color", reports),
                fog_color: self.environment_color(id, &env, "fog_color", reports),
                ambient: nonneg_finite(number(&env, "ambient")),
                fog_density: nonneg_finite(number(&env, "fog_density")),
                fog_anisotropy: finite_or(number(&env, "fog_anisotropy"), 0.2).clamp(-0.9, 0.9),
                fog_ambient: finite_or(number(&env, "fog_ambient"), 0.3).clamp(0.0, 1.0),
                fog_height: finite_or(number(&env, "fog_height"), 0.0),
                fog_height_falloff: nonneg_finite(number(&env, "fog_height_falloff")),
                fog_length: {
                    let l = number(&env, "fog_length");
                    if l.is_finite() && l > 0.0 { l } else { 64.0 }
                },
                fog_start: nonneg_finite(number(&env, "fog_start")),
                fog_sky_affect: finite_or(number(&env, "fog_sky_affect"), 1.0).clamp(0.0, 1.0),
                atmosphere: flag(&env, "atmosphere", false),
                bloom: finite_or(number(&env, "bloom"), 0.0).clamp(0.0, 1.0),
                sky_mode,
                backdrop,
                backdrop_yaw,
                backdrop_brightness,
                diffuse_environment: EnvironmentLight {
                    yaw: finite_or(number(&env, "diffuse_env_yaw"), 0.0),
                    intensity: nonneg_finite(number(&env, "diffuse_env_intensity")),
                },
                reflection_environment: EnvironmentLight {
                    yaw: finite_or(number(&env, "reflection_env_yaw"), 0.0),
                    intensity: nonneg_finite(number(&env, "reflection_env_intensity")),
                },
                baked_lighting: flag(&env, "baked_lighting", true),
                mist: Mist {
                    thin_color: self
                        .environment_color(id, &env, "mist_thin_color", reports)
                        .map(srgb_to_linear),
                    dense_color: self
                        .environment_color(id, &env, "mist_dense_color", reports)
                        .map(srgb_to_linear),
                    opacity: finite_or(number(&env, "mist_opacity"), 0.0).clamp(0.0, 1.0),
                    width: nonneg_finite(number(&env, "mist_width")),
                    height: nonneg_finite(number(&env, "mist_height")),
                    drift: [
                        finite_or(drift_x as f32, -0.025 / 7.0),
                        finite_or(drift_y as f32, 0.035 / 3.0),
                    ],
                },
                exposure: Exposure {
                    stops: finite_or(number(&env, "exposure_stops"), 0.0),
                    automatic,
                },
                local_exposure: LocalExposure {
                    highlight_contrast: finite_or(number(&env, "local_exposure_highlights"), 1.0)
                        .clamp(0.0, 1.0),
                    shadow_contrast: finite_or(number(&env, "local_exposure_shadows"), 1.0)
                        .clamp(0.0, 1.0),
                },
                color_grading: ColorGrading {
                    global: ColorGradingGlobal {
                        temperature: finite_or(number(&env, "grade_temperature"), 0.0),
                        tint: finite_or(number(&env, "grade_tint"), 0.0),
                        hue: finite_or(number(&env, "grade_hue"), 0.0),
                        post_saturation: nonneg_finite(number(&env, "grade_post_saturation")),
                        midtones_start: finite_or(number(&env, "grade_midtones_start"), 0.2),
                        midtones_end: finite_or(number(&env, "grade_midtones_end"), 0.7),
                    },
                    shadows: grading_section(&env, "shadows"),
                    midtones: grading_section(&env, "midtones"),
                    highlights: grading_section(&env, "highlights"),
                    agx_look,
                },
                ambient_occlusion_radius: finite_or(number(&env, "ao_radius"), 0.5)
                    .clamp(0.01, 10000.0),
                screen_space_indirect_radius: finite_or(number(&env, "ssgi_radius"), 5.0)
                    .clamp(1.0, 25.0),
                shadow_softness: finite_or(number(&env, "shadow_softness"), 1.0).max(0.0),
                outline_width: nonneg_finite(number(&env, "outline_width")),
                outline_visible_color,
                outline_hidden_color,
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
            let shadow_cascades = component
                .get("shadow_cascades")
                .and_then(Value::as_i64)
                .unwrap_or(2)
                .clamp(1, 4) as u32;
            frame.scene3d.lights.push(Sun3d {
                direction,
                color: [r, g, b],
                illuminance,
                shadow_distance: nonneg_finite(number(&component, "shadow_distance")),
                shadow_cascades,
                shadow_opacity: finite_or(number(&component, "shadow_opacity"), 1.0)
                    .clamp(0.0, 1.0),
                fog_energy: nonneg_finite(number(&component, "fog_energy")),
                angular_diameter: finite_or(number(&component, "angular_diameter"), 0.53)
                    .to_radians()
                    .clamp(0.0, std::f32::consts::FRAC_PI_2),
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

    fn draw_volumes_and_probes(
        &mut self,
        world: &World,
        frame: &mut Frame,
        alpha: f32,
        placed: &mut Placed3d,
        reports: &mut Vec<Diagnostic>,
    ) {
        // Dynamic diffuse GI probe lattice (DDGI): lowest visible entity wins.
        for id in world.entities_with(&["dynamic_gi_volume3d"]) {
            if !world.effective_visible(id) {
                continue;
            }
            let c = world
                .component(id, "dynamic_gi_volume3d")
                .expect("dynamic_gi_volume3d entity");
            if !visible(&c) {
                continue;
            }
            let matrix = self.placed3d(world, id, alpha, placed);
            let pos = matrix.transform_point3(Vec3::ZERO);
            let spacing = vec3_field(&c, "spacing", Vec3::splat(2.0));
            let px = c
                .get("probes_x")
                .and_then(Value::as_i64)
                .unwrap_or(8)
                .clamp(2, 256) as u32;
            let py = c
                .get("probes_y")
                .and_then(Value::as_i64)
                .unwrap_or(4)
                .clamp(2, 256) as u32;
            let pz = c
                .get("probes_z")
                .and_then(Value::as_i64)
                .unwrap_or(8)
                .clamp(2, 256) as u32;
            let probes = [px, py, pz];
            if !pos.is_finite() || !spacing.is_finite() || !spacing.cmpgt(Vec3::ZERO).all() {
                self.once(reports, &format!("dynamic_gi_volume3d {id}"), || {
                    format!("entity {id}: dynamic_gi_volume3d needs finite position and positive spacing")
                });
                break;
            }
            let origin = if flag(&c, "centered", true) {
                let extent = spacing * (Vec3::new(px as f32, py as f32, pz as f32) - Vec3::ONE);
                pos - extent * 0.5
            } else {
                pos
            };
            frame.scene3d.dynamic_gi_volume = Some(DynamicGiVolume {
                origin,
                spacing,
                probes,
            });
            break;
        }

        // Localized fog volumes.
        for id in world.entities_with(&["fog_volume3d"]) {
            if !world.effective_visible(id) {
                continue;
            }
            let c = world
                .component(id, "fog_volume3d")
                .expect("fog_volume3d entity");
            if !visible(&c) {
                continue;
            }
            let matrix = self.placed3d(world, id, alpha, placed);
            let (scale, rotation, center) = matrix.to_scale_rotation_translation();
            let base_size = vec3_field(&c, "size", Vec3::splat(2.0));
            let size = (base_size * scale.abs()).max(Vec3::splat(0.001));
            let Some([r, g, b, _]) = self.color(id, "fog_volume3d", &c, reports) else {
                continue;
            };
            if !center.is_finite() || !size.is_finite() {
                continue;
            }
            frame.scene3d.fog_volumes.push(FogVolume {
                center,
                rotation: rotation.normalize(),
                size,
                density: nonneg_finite(number(&c, "density")),
                albedo: [r, g, b].map(srgb_to_linear),
                edge_fade: nonneg_finite(number(&c, "edge_fade")),
            });
        }

        // Ground mist billboard positions.
        for id in world.entities_with(&["mist3d"]) {
            if !world.effective_visible(id) {
                continue;
            }
            let c = world.component(id, "mist3d").expect("mist3d entity");
            if !visible(&c) {
                continue;
            }
            let matrix = self.placed3d(world, id, alpha, placed);
            let pos = matrix.transform_point3(Vec3::ZERO);
            if pos.is_finite() {
                frame.scene3d.mist_positions.push(pos.to_array());
            }
        }

        // Planar reflectors.
        for id in world.entities_with(&["planar_reflector3d"]) {
            if !world.effective_visible(id) {
                continue;
            }
            let c = world
                .component(id, "planar_reflector3d")
                .expect("planar_reflector3d entity");
            if !visible(&c) {
                continue;
            }
            let matrix = self.placed3d(world, id, alpha, placed);
            let origin = matrix.transform_point3(Vec3::ZERO);
            let local_normal = vec3_field(&c, "normal", Vec3::Y);
            let Some(normal) = matrix.transform_vector3(local_normal).try_normalize() else {
                self.once(reports, &format!("planar_reflector3d {id}"), || {
                    format!("entity {id}: planar_reflector3d needs a nonzero normal")
                });
                continue;
            };
            if !origin.is_finite() {
                continue;
            }
            frame.scene3d.planar_reflectors.push(PlanarReflector3d {
                entity: id.0,
                reflector: PlanarReflector::new(origin, normal),
            });
        }

        // Live GPU specular reflection probes.
        for id in world.entities_with(&["reflection_probe3d"]) {
            if !world.effective_visible(id) {
                continue;
            }
            let c = world
                .component(id, "reflection_probe3d")
                .expect("reflection_probe3d entity");
            if !visible(&c) {
                continue;
            }
            let matrix = self.placed3d(world, id, alpha, placed);
            let (scale, rotation, center) = matrix.to_scale_rotation_translation();
            let rigid = Mat4::from_rotation_translation(rotation.normalize(), center);
            let world_to_local = rigid.inverse();
            let size =
                (vec3_field(&c, "size", Vec3::splat(10.0)) * scale.abs()).max(Vec3::splat(0.01));
            let half = size * 0.5;
            let influence = SpecularProbeBox {
                min: -half,
                max: half,
            };
            let blend = vec3_field(&c, "blend", Vec3::splat(0.5)).max(Vec3::ZERO);
            let proxy = if flag(&c, "box_projection", true) {
                let raw_proxy = vec3_field(&c, "proxy_size", Vec3::ZERO);
                let proxy_size = if raw_proxy.cmpgt(Vec3::ZERO).all() {
                    raw_proxy * scale.abs()
                } else {
                    size
                };
                let phalf = proxy_size * 0.5;
                Some(SpecularProbeBox {
                    min: -phalf,
                    max: phalf,
                })
            } else {
                None
            };
            let face_size = c
                .get("face_size")
                .and_then(Value::as_i64)
                .unwrap_or(128)
                .clamp(64, 2048) as u32;
            let face_size = face_size.next_power_of_two().clamp(64, 2048);
            let hidden_groups = c
                .get("hidden_groups")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .clamp(0, i64::from(u32::MAX)) as u32;
            let refresh = match text(&c, "refresh") {
                "once" | "" => ReflectionProbeRefresh::Once,
                "always" => ReflectionProbeRefresh::Always,
                "face_per_frame" => ReflectionProbeRefresh::FacePerFrame,
                unknown => {
                    self.once(
                        reports,
                        &format!("reflection_probe3d.refresh={unknown}"),
                        || {
                            format!(
                                "entity {id}: unknown reflection_probe3d.refresh `{unknown}`; using once"
                            )
                        },
                    );
                    ReflectionProbeRefresh::Once
                }
            };
            if !center.is_finite() || !world_to_local.is_finite() {
                continue;
            }
            frame.scene3d.reflection_probes.push(ReflectionProbe3d {
                entity: id.0,
                probe: LiveSpecularProbe {
                    center,
                    world_to_local,
                    influence,
                    blend,
                    proxy,
                    face_size,
                    hidden_groups,
                },
                refresh,
            });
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

fn flag(c: &Component<'_>, field: &str, default: bool) -> bool {
    c.get(field).and_then(Value::as_bool).unwrap_or(default)
}

fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

fn nonneg_finite(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

fn vec3_field(c: &Component<'_>, field: &str, default: Vec3) -> Vec3 {
    let Some((x, y, z)) = c.get(field).and_then(Value::as_vec3) else {
        return default;
    };
    let v = Vec3::new(x as f32, y as f32, z as f32);
    if v.is_finite() { v } else { default }
}

fn grading_section(c: &Component<'_>, prefix: &str) -> ColorGradingSection {
    let sat = format!("grade_{prefix}_saturation");
    let con = format!("grade_{prefix}_contrast");
    let gam = format!("grade_{prefix}_gamma");
    let gai = format!("grade_{prefix}_gain");
    let lif = format!("grade_{prefix}_lift");
    ColorGradingSection {
        saturation: nonneg_finite(number(c, &sat)),
        contrast: nonneg_finite(number(c, &con)),
        gamma: {
            let g = number(c, &gam);
            if g.is_finite() && g > 0.0 { g } else { 1.0 }
        },
        gain: nonneg_finite(number(c, &gai)),
        lift: finite_or(number(c, &lif), 0.0),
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
    let specular = number(component, "specular");
    let fog_energy = number(component, "fog_energy");
    let shadow_opacity = number(component, "shadow_opacity");
    let position = matrix.transform_point3(Vec3::ZERO);
    if !position.is_finite()
        || ![
            intensity,
            range,
            radius,
            specular,
            fog_energy,
            shadow_opacity,
        ]
        .into_iter()
        .all(f32::is_finite)
        || intensity < 0.
        || range <= 0.
        || radius < 0.
        || specular < 0.
        || fog_energy < 0.
        || !(0. ..=1.).contains(&shadow_opacity)
    {
        return Err(
            "expected a finite position, positive range, shadow_opacity in 0..=1, and nonnegative intensity, radius, specular and fog energy",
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
        "rect" | "rectangle" => {
            let width = number(component, "width");
            let height = number(component, "height");
            if !width.is_finite() || !height.is_finite() || width <= 0. || height <= 0. {
                return Err("rectangle light needs positive width and height");
            }
            let direction = matrix
                .transform_vector3(Vec3::NEG_Z)
                .try_normalize()
                .ok_or("rectangle light needs a nonzero direction")?;
            let width_axis = matrix
                .transform_vector3(Vec3::X)
                .try_normalize()
                .ok_or("rectangle light needs a nonzero width axis")?;
            LightShape::Rect {
                direction,
                width_axis,
                width,
                height,
            }
        }
        _ => return Err("shape must be point, spot or rect"),
    };
    Ok(Light {
        position,
        color,
        intensity,
        range,
        shape,
        baked: flag(component, "baked", false),
        specular,
        fog_energy,
        casts_shadow: flag(component, "casts_shadow", false),
        shadow_opacity,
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
