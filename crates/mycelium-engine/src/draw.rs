//! Builds the client's 2D draw list and optional 3D scene from world components.

use std::collections::{HashMap, HashSet};

use mycelium_client::{Align, Color, Ctx, Drawable, Frame, TextureId, Vec2};
use mycelium_core::{
    Component, ContentSource, Diagnostic, DiagnosticKind, EntityId, Transform, Value, World,
};

#[cfg(feature = "render-3d")]
mod pose3d;
#[cfg(feature = "render-3d")]
pub use pose3d::ModelRig;
#[cfg(feature = "render-3d")]
mod scene3d;

/// The components that put something on screen.
const DRAWABLES: [&str; 4] = ["rect", "circle", "sprite", "text"];

#[derive(Default)]
pub(crate) struct Drawing {
    /// Textures by content path; `None` for one that failed to load.
    textures: HashMap<String, Option<(TextureId, Vec2)>>,
    previous: Placements,
    #[cfg(feature = "render-3d")]
    pub(crate) models: scene3d::Models,
    /// Problems already reported, so each is reported once.
    reported: HashSet<String>,
}

/// Snapshot of the placements being interpolated, including a remote client's
/// partially shown step when a newer packet arrives.
#[derive(Default)]
pub(crate) struct Placements {
    flat: HashMap<EntityId, Transform>,
    #[cfg(feature = "render-3d")]
    locals: HashMap<EntityId, scene3d::Local>,
}

impl Drawing {
    /// Load every sprite texture not loaded yet. Needs a renderer.
    pub(crate) fn load_textures(
        &mut self,
        world: &World,
        source: &dyn ContentSource,
        ctx: &mut Ctx<'_>,
        reports: &mut Vec<Diagnostic>,
    ) {
        if ctx.canvas().is_none() {
            return;
        }
        for id in world.entities_with(&["sprite"]) {
            let Some(path) = world.field(id, "sprite", "texture").and_then(Value::as_str) else {
                continue;
            };
            if path.is_empty() || self.textures.contains_key(path) {
                continue;
            }
            let loaded = source
                .read(path)
                .and_then(|bytes| ctx.load_texture(&bytes).map_err(|e| e.to_string()));
            let texture = match loaded {
                Ok(texture) => {
                    let (w, h) = ctx.texture_size(texture).unwrap_or((1, 1));
                    Some((texture, Vec2::new(w as f32, h as f32)))
                }
                Err(problem) => {
                    reports.push(report(path, format!("texture `{path}`: {problem}")));
                    None
                }
            };
            self.textures.insert(path.to_string(), texture);
        }
    }

    /// Read changed assets again and show newly authored 3D placements immediately.
    #[cfg(feature = "editor")]
    pub(crate) fn reloaded(&mut self, reload: &crate::tools::Reload) {
        #[cfg(feature = "render-3d")]
        if reload
            .report
            .reloaded
            .iter()
            .any(|entry| entry.kind == mycelium_core::FileKind::Prefab)
        {
            // A prefab edit takes effect between ticks. A pose from the old
            // definition is no starting point for this frame's interpolation.
            self.previous.locals.clear();
        }
        for path in &reload.changed {
            self.textures.remove(path);
            #[cfg(feature = "render-3d")]
            self.models.invalidate(path);
        }
    }

    /// Record where drawn things are before a step, to interpolate from.
    pub(crate) fn remember(&mut self, world: &World) {
        self.previous = self.shown(world, 1.0);
    }

    pub(crate) fn shown(&self, world: &World, alpha: f32) -> Placements {
        Placements {
            flat: world
                .entities()
                .filter(|id| is_drawn(world, *id))
                .map(|id| (id, self.placed(world, id, alpha)))
                .collect(),
            #[cfg(feature = "render-3d")]
            locals: world
                .entities_with(&["transform3d"])
                .filter_map(|id| self.local3d(world, id, alpha).map(|local| (id, local)))
                .collect(),
        }
    }

    pub(crate) fn start_from(&mut self, shown: Placements) {
        self.previous = shown;
    }

    /// Fill `frame` with the world drawn `alpha` of the way from before the
    /// latest step to now.
    pub(crate) fn draw(
        &mut self,
        world: &World,
        frame: &mut Frame,
        alpha: f32,
        reports: &mut Vec<Diagnostic>,
    ) {
        #[cfg(feature = "render-3d")]
        self.draw3d(world, frame, alpha, reports);
        let mut camera_done = false;
        for id in world.entities() {
            if !is_drawn(world, id) {
                continue;
            }
            let t = self.placed(world, id, alpha);
            if !camera_done && let Some(camera) = world.component(id, "camera") {
                camera_done = true;
                let zoom = number(&camera, "zoom");
                if zoom > 0.0 {
                    frame.camera.center = t.position;
                    frame.camera.zoom = zoom;
                } else {
                    self.once(reports, &format!("camera.zoom={zoom}"), || {
                        format!("entity {id}: camera.zoom must be above 0, not {zoom}")
                    });
                }
            }
            if !world.effective_visible(id) {
                continue;
            }
            for kind in DRAWABLES {
                let Some(c) = world.component(id, kind) else {
                    continue;
                };
                if !visible(&c) {
                    continue;
                }
                let Some(color) = self.color(id, kind, &c, reports) else {
                    continue;
                };
                let drawable = match kind {
                    "rect" => Drawable::Rect {
                        center: t.position,
                        size: vec2(&c, "size") * t.scale.abs(),
                        rotation: t.rotation,
                        color,
                    },
                    "circle" => Drawable::Circle {
                        center: t.position,
                        radius: number(&c, "radius") * t.scale.abs().max_element(),
                        color,
                    },
                    "sprite" => {
                        let path = text(&c, "texture");
                        let Some(Some((texture, pixels))) = self.textures.get(path) else {
                            if path.is_empty() {
                                self.once(reports, &format!("{id}.sprite"), || {
                                    format!("entity {id}: sprite.texture is empty")
                                });
                            }
                            continue;
                        };
                        let size = vec2(&c, "size");
                        let fit = if size == Vec2::ZERO {
                            Vec2::ONE
                        } else {
                            size / *pixels
                        };
                        Drawable::Sprite {
                            texture: *texture,
                            position: t.position,
                            rotation: t.rotation,
                            scale: fit * t.scale,
                            tint: color,
                        }
                    }
                    _ => {
                        let size = number(&c, "size") * t.scale.y.abs();
                        let align = match text(&c, "align") {
                            "left" => Align::Left,
                            "right" => Align::Right,
                            "center" => Align::Center,
                            other => {
                                self.once(reports, &format!("text.align={other}"), || {
                                    format!(
                                        "entity {id}: text.align `{other}` is not left, center or right"
                                    )
                                });
                                Align::Center
                            }
                        };
                        // Centred vertically on the entity; the client places
                        // text by its top edge.
                        Drawable::Text {
                            text: text(&c, "text").to_string(),
                            position: t.position - Vec2::new(0.0, size / 2.0),
                            size,
                            color,
                            align,
                        }
                    }
                };
                let z = number(&c, "z");
                if c.get("screen").and_then(Value::as_bool) == Some(true) {
                    frame.push_screen(z, drawable);
                } else {
                    frame.push(z, drawable);
                }
            }
        }
    }

    /// An entity's world transform, interpolated from before the latest step.
    pub(crate) fn placed(&self, world: &World, id: EntityId, alpha: f32) -> Transform {
        let now = world.world_transform(id);
        match self.previous.flat.get(&id) {
            Some(before) if alpha < 1.0 => Transform {
                position: before.position.lerp(now.position, alpha),
                rotation: before.rotation + (now.rotation - before.rotation) * alpha,
                scale: before.scale.lerp(now.scale, alpha),
            },
            _ => now,
        }
    }

    fn color(
        &mut self,
        id: EntityId,
        kind: &str,
        c: &Component<'_>,
        reports: &mut Vec<Diagnostic>,
    ) -> Option<Color> {
        let value = text(c, "color");
        let color = parse_color(value);
        if color.is_none() {
            self.once(reports, &format!("{kind}.color={value}"), || {
                format!(
                    "entity {id}: {kind}.color `{value}` is not #rrggbb or #rrggbbaa; not drawn"
                )
            });
        }
        color
    }

    fn once(&mut self, reports: &mut Vec<Diagnostic>, key: &str, message: impl FnOnce() -> String) {
        if self.reported.insert(key.to_string()) {
            reports.push(report("", message()));
        }
    }
}

/// Draw `message` over everything, in the middle of the canvas, on as many
/// lines as its width takes.
pub(crate) fn message(frame: &mut Frame, message: &str) {
    const SIZE: f32 = 18.0;
    const LINE: f32 = SIZE * 1.4;
    const PAD: f32 = 12.0;
    // Above every item a game draws.
    const Z: f32 = 1.0e6 - 2.0;
    // The bundled font's average glyph, as a share of its size.
    const GLYPH: f32 = 0.48;
    let canvas = frame.canvas_size();
    let fits = (((canvas.x - 4.0 * PAD) / (SIZE * GLYPH)) as usize).max(1);
    let mut lines: Vec<String> = Vec::new();
    for word in message.split_whitespace() {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= fits => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    let longest = lines.iter().map(|line| line.chars().count()).max();
    let width = longest.unwrap_or(0) as f32 * SIZE * GLYPH + 2.0 * PAD;
    let height = lines.len() as f32 * LINE + 2.0 * PAD;
    let center = canvas * 0.5;
    frame.push_screen(
        Z,
        Drawable::rect(center, Vec2::new(width, height), [0.0, 0.0, 0.0, 0.75]),
    );
    let top = center.y - height * 0.5 + PAD + (LINE - SIZE) * 0.5;
    for (row, text) in lines.into_iter().enumerate() {
        frame.push_screen(
            Z + 1.0,
            Drawable::Text {
                text,
                position: Vec2::new(center.x, top + row as f32 * LINE),
                size: SIZE,
                color: [1.0, 1.0, 1.0, 1.0],
                align: Align::Center,
            },
        );
    }
}

fn report(file: &str, message: String) -> Diagnostic {
    Diagnostic {
        kind: DiagnosticKind::Content,
        file: file.to_string(),
        line: None,
        message,
    }
}

fn is_drawn(world: &World, id: EntityId) -> bool {
    DRAWABLES
        .iter()
        .chain(&["camera"])
        .any(|kind| world.component(id, kind).is_some())
}

/// `#rrggbb` or `#rrggbbaa` as straight-alpha sRGB.
pub(crate) fn parse_color(text: &str) -> Option<Color> {
    let hex = text.strip_prefix('#')?;
    if !(hex.len() == 6 || hex.len() == 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |i: usize| {
        hex.get(i..i + 2)
            .map_or(Some(255), |pair| u8::from_str_radix(pair, 16).ok())
            .map(|v| f32::from(v) / 255.0)
    };
    Some([channel(0)?, channel(2)?, channel(4)?, channel(6)?])
}

fn number(c: &Component<'_>, field: &str) -> f32 {
    c.get(field).and_then(Value::as_f64).unwrap_or(0.0) as f32
}

fn vec2(c: &Component<'_>, field: &str) -> Vec2 {
    let (x, y) = c.get(field).and_then(Value::as_vec2).unwrap_or((0.0, 0.0));
    Vec2::new(x as f32, y as f32)
}

fn text<'a>(c: &Component<'a>, field: &str) -> &'a str {
    c.get(field).and_then(Value::as_str).unwrap_or("")
}

fn visible(c: &Component<'_>) -> bool {
    c.get("visible").and_then(Value::as_bool) != Some(false)
}
