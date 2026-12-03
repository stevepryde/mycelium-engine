//! Builds the client's 2D draw list and optional 3D scene from world components.

use std::collections::{HashMap, HashSet};

use mycelium_client::{Align, Color, Ctx, Drawable, Frame, SourceRect, TextureId, Vec2};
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
const DRAWABLES: [&str; 5] = ["rect", "circle", "sprite", "tile_strip", "text"];

/// Upper bound on center tiles emitted by a single `tile_strip`.
const MAX_STRIP_TILES: usize = 65_536;

/// Tolerance for matching exact tile boundaries without emitting hair-thin slivers.
const STRIP_EPS: f32 = 1e-4;

/// One loaded tile input to [`layout_tile_strip`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StripTile<T> {
    pub texture: T,
    pub pixels: Vec2,
}

/// One placed sprite quad emitted by [`layout_tile_strip`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StripPiece<T> {
    pub texture: T,
    /// Center offset in local strip space (strip centred at `(0, 0)`).
    pub offset: Vec2,
    /// Drawn size in local strip units (`src_size * scale`).
    pub size: Vec2,
    /// Sprite scale multiplying `src` size (or full texture size when `src` is `None`).
    pub scale: Vec2,
    /// Source sub-rect in texture pixels, or `None` for the full tile.
    pub src: Option<SourceRect>,
}

/// Lay out a horizontal tiled strip centred at `(0, 0)` with optional fixed
/// end caps and a repeating center tile. Partially filled tiles clip cleanly
/// via `src` instead of stretching.
pub(crate) fn layout_tile_strip<T: Copy>(
    left: Option<StripTile<T>>,
    center: Option<StripTile<T>>,
    right: Option<StripTile<T>>,
    size: Vec2,
    tile_size: Vec2,
) -> Vec<StripPiece<T>> {
    if !(size.x.is_finite()
        && size.y.is_finite()
        && tile_size.x.is_finite()
        && tile_size.y.is_finite()
        && size.x >= 0.0
        && size.y >= 0.0
        && tile_size.x >= 0.0
        && tile_size.y >= 0.0)
    {
        return Vec::new();
    }
    let valid = |tile: Option<StripTile<T>>| {
        tile.filter(|t| {
            t.pixels.x.is_finite()
                && t.pixels.y.is_finite()
                && t.pixels.x > 0.0
                && t.pixels.y > 0.0
        })
    };
    let left = valid(left);
    let center = valid(center);
    let right = valid(right);

    let first_native_h = center
        .or(left)
        .or(right)
        .map(|t| t.pixels.y)
        .unwrap_or(0.0);
    let strip_h = if size.y > 0.0 {
        size.y
    } else if tile_size.y > 0.0 {
        tile_size.y
    } else {
        first_native_h
    };
    if !strip_h.is_finite() || strip_h <= 0.0 {
        return Vec::new();
    }

    let tile_width = |tile: StripTile<T>| -> f32 {
        if tile_size.x > 0.0 {
            tile_size.x
        } else {
            tile.pixels.x * (strip_h / tile.pixels.y)
        }
    };
    let left_w = left.map_or(0.0, tile_width);
    let center_w = center.map_or(0.0, tile_width);
    let right_w = right.map_or(0.0, tile_width);

    let strip_w = if size.x > 0.0 {
        size.x
    } else {
        left_w + center_w + right_w
    };
    if !strip_w.is_finite() || strip_w <= 0.0 {
        return Vec::new();
    }

    let (drawn_left_w, drawn_right_w) = match (left, right) {
        (Some(_), Some(_)) if left_w + right_w > strip_w => {
            let lw = strip_w * (left_w / (left_w + right_w));
            (lw, (strip_w - lw).max(0.0))
        }
        _ => (left_w.min(strip_w), right_w.min(strip_w)),
    };
    let mid_span = (strip_w - drawn_left_w - drawn_right_w).max(0.0);

    let mut pieces = Vec::new();

    if let Some(tile) = left
        && drawn_left_w > STRIP_EPS
    {
        let scale = Vec2::new(left_w / tile.pixels.x, strip_h / tile.pixels.y);
        let clipped = drawn_left_w < left_w - STRIP_EPS;
        let src = clipped.then(|| {
            SourceRect::new(
                0.0,
                0.0,
                tile.pixels.x * (drawn_left_w / left_w),
                tile.pixels.y,
            )
        });
        pieces.push(StripPiece {
            texture: tile.texture,
            offset: Vec2::new(-strip_w * 0.5 + drawn_left_w * 0.5, 0.0),
            size: Vec2::new(drawn_left_w, strip_h),
            scale,
            src,
        });
    }

    if let Some(tile) = center
        && mid_span > STRIP_EPS
        && center_w > STRIP_EPS
    {
        let needed = (mid_span / center_w).ceil();
        if needed <= MAX_STRIP_TILES as f32 {
            let start_x = -strip_w * 0.5 + drawn_left_w;
            let scale = Vec2::new(center_w / tile.pixels.x, strip_h / tile.pixels.y);
            let full_tiles = ((mid_span + STRIP_EPS) / center_w).floor() as usize;
            for i in 0..full_tiles {
                let x = start_x + (i as f32 + 0.5) * center_w;
                pieces.push(StripPiece {
                    texture: tile.texture,
                    offset: Vec2::new(x, 0.0),
                    size: Vec2::new(center_w, strip_h),
                    scale,
                    src: None,
                });
            }
            let covered = full_tiles as f32 * center_w;
            let rem = mid_span - covered;
            if rem > STRIP_EPS {
                let clipped_px = tile.pixels.x * (rem / center_w);
                pieces.push(StripPiece {
                    texture: tile.texture,
                    offset: Vec2::new(start_x + covered + rem * 0.5, 0.0),
                    size: Vec2::new(rem, strip_h),
                    scale,
                    src: Some(SourceRect::new(0.0, 0.0, clipped_px, tile.pixels.y)),
                });
            }
        }
    }

    if let Some(tile) = right
        && drawn_right_w > STRIP_EPS
    {
        let scale = Vec2::new(right_w / tile.pixels.x, strip_h / tile.pixels.y);
        let clipped = drawn_right_w < right_w - STRIP_EPS;
        let src = clipped.then(|| {
            let clipped_px = tile.pixels.x * (drawn_right_w / right_w);
            SourceRect::new(
                tile.pixels.x - clipped_px,
                0.0,
                clipped_px,
                tile.pixels.y,
            )
        });
        pieces.push(StripPiece {
            texture: tile.texture,
            offset: Vec2::new(strip_w * 0.5 - drawn_right_w * 0.5, 0.0),
            size: Vec2::new(drawn_right_w, strip_h),
            scale,
            src,
        });
    }

    pieces
}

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
    #[cfg(feature = "render-3d")]
    poses: HashMap<EntityId, pose3d::ShownPose>,
}

impl Drawing {
    /// Load every sprite and tile-strip texture not loaded yet. Needs a renderer.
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
            if let Some(path) = world.field(id, "sprite", "texture").and_then(Value::as_str) {
                self.load_texture(path, source, ctx, reports);
            }
        }
        for id in world.entities_with(&["tile_strip"]) {
            for field in ["left", "center", "right"] {
                if let Some(path) = world
                    .field(id, "tile_strip", field)
                    .and_then(Value::as_str)
                {
                    self.load_texture(path, source, ctx, reports);
                }
            }
        }
    }

    fn load_texture(
        &mut self,
        path: &str,
        source: &dyn ContentSource,
        ctx: &mut Ctx<'_>,
        reports: &mut Vec<Diagnostic>,
    ) {
        if path.is_empty() || self.textures.contains_key(path) {
            return;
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
            self.previous.poses.clear();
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
            #[cfg(feature = "render-3d")]
            poses: self.shown_poses(world, alpha),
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
                    frame.camera.rotation = t.rotation;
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
                let z = number(&c, "z");
                let screen = c.get("screen").and_then(Value::as_bool) == Some(true);
                let push = |frame: &mut Frame, drawable: Drawable| {
                    if screen {
                        frame.push_screen(z, drawable);
                    } else {
                        frame.push(z, drawable);
                    }
                };
                match kind {
                    "rect" => push(
                        frame,
                        Drawable::Rect {
                            center: t.position,
                            size: vec2(&c, "size") * t.scale.abs(),
                            rotation: t.rotation,
                            color,
                        },
                    ),
                    "circle" => push(
                        frame,
                        Drawable::Circle {
                            center: t.position,
                            radius: number(&c, "radius") * t.scale.abs().max_element(),
                            color,
                        },
                    ),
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
                        push(
                            frame,
                            Drawable::Sprite {
                                texture: *texture,
                                position: t.position,
                                rotation: t.rotation,
                                scale: fit * t.scale,
                                tint: color,
                                src: None,
                            },
                        );
                    }
                    "tile_strip" => {
                        let left_path = text(&c, "left");
                        let center_path = text(&c, "center");
                        let right_path = text(&c, "right");
                        if left_path.is_empty() && center_path.is_empty() && right_path.is_empty() {
                            self.once(reports, &format!("{id}.tile_strip"), || {
                                format!(
                                    "entity {id}: tile_strip has no left, center or right texture"
                                )
                            });
                            continue;
                        }
                        let resolve = |path: &str| -> Option<StripTile<TextureId>> {
                            if path.is_empty() {
                                return None;
                            }
                            self.textures
                                .get(path)
                                .and_then(|entry| *entry)
                                .map(|(texture, pixels)| StripTile { texture, pixels })
                        };
                        let pieces = layout_tile_strip(
                            resolve(left_path),
                            resolve(center_path),
                            resolve(right_path),
                            vec2(&c, "size"),
                            vec2(&c, "tile_size"),
                        );
                        for piece in pieces {
                            let scaled = piece.offset * t.scale;
                            let offset = if t.rotation == 0.0 {
                                scaled
                            } else {
                                Vec2::from_angle(t.rotation).rotate(scaled)
                            };
                            push(
                                frame,
                                Drawable::Sprite {
                                    texture: piece.texture,
                                    position: t.position + offset,
                                    rotation: t.rotation,
                                    scale: piece.scale * t.scale,
                                    tint: color,
                                    src: piece.src,
                                },
                            );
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
                        // text by its top edge and rotates around that anchor.
                        let top_offset = if t.rotation == 0.0 {
                            Vec2::new(0.0, -size * 0.5)
                        } else {
                            Vec2::from_angle(t.rotation).rotate(Vec2::new(0.0, -size * 0.5))
                        };
                        push(
                            frame,
                            Drawable::Text {
                                text: text(&c, "text").to_string(),
                                position: t.position + top_offset,
                                size,
                                rotation: t.rotation,
                                color,
                                align,
                            },
                        );
                    }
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
                rotation: 0.0,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(name: &'static str, w: f32, h: f32) -> StripTile<&'static str> {
        StripTile {
            texture: name,
            pixels: Vec2::new(w, h),
        }
    }

    fn assert_close(actual: f32, expected: f32, label: &str) {
        assert!(
            (actual - expected).abs() <= 1e-4,
            "{label}: got {actual}, expected {expected}"
        );
    }

    fn assert_strip_spans(pieces: &[StripPiece<&'static str>], expected_width: f32, expected_h: f32) {
        assert!(!pieces.is_empty(), "expected non-empty strip");
        let mut cursor = -expected_width * 0.5;
        for (i, piece) in pieces.iter().enumerate() {
            assert_close(piece.offset.y, 0.0, &format!("piece {i} y"));
            assert_close(piece.size.y, expected_h, &format!("piece {i} height"));
            let left = piece.offset.x - piece.size.x * 0.5;
            let right = piece.offset.x + piece.size.x * 0.5;
            assert_close(left, cursor, &format!("piece {i} left flush"));
            let src_size = piece
                .src
                .map_or(Vec2::new(18.0, 18.0), |r| Vec2::new(r.width, r.height));
            // Verify drawn width equals src_width * scale.x when tiles are 18x18.
            if (piece.size.x - src_size.x * piece.scale.x).abs() > 1e-3 {
                panic!(
                    "piece {i} drawn width {} != src_w * scale.x ({})",
                    piece.size.x,
                    src_size.x * piece.scale.x
                );
            }
            cursor = right;
        }
        assert_close(cursor, expected_width * 0.5, "strip right edge");
    }

    #[test]
    fn tile_strip_exact_multiple_emits_only_full_tiles() {
        let l = Some(tile("L", 18.0, 18.0));
        let c = Some(tile("C", 18.0, 18.0));
        let r = Some(tile("R", 18.0, 18.0));
        // 18 + 4 * 18 + 18 = 108
        let pieces = layout_tile_strip(l, c, r, Vec2::new(108.0, 18.0), Vec2::ZERO);
        assert_eq!(pieces.len(), 6);
        assert_eq!(pieces[0].texture, "L");
        assert!(pieces[0].src.is_none());
        for p in &pieces[1..5] {
            assert_eq!(p.texture, "C");
            assert!(p.src.is_none());
            assert_eq!(p.scale, Vec2::ONE);
        }
        assert_eq!(pieces[5].texture, "R");
        assert!(pieces[5].src.is_none());
        assert_strip_spans(&pieces, 108.0, 18.0);
    }

    #[test]
    fn tile_strip_non_multiple_140_and_178_clip_final_center_tile() {
        let l = Some(tile("L", 18.0, 18.0));
        let c = Some(tile("C", 18.0, 18.0));
        let r = Some(tile("R", 18.0, 18.0));

        // 140 = 18 (L) + 5 * 18 (C) + 14 (clipped C) + 18 (R)
        let p140 = layout_tile_strip(l, c, r, Vec2::new(140.0, 18.0), Vec2::ZERO);
        assert_eq!(p140.len(), 8);
        assert_eq!(p140[0].texture, "L");
        assert!(p140[0].src.is_none());
        for piece in &p140[1..6] {
            assert_eq!(piece.texture, "C");
            assert!(piece.src.is_none());
            assert_eq!(piece.scale, Vec2::ONE);
        }
        let partial = p140[6];
        assert_eq!(partial.texture, "C");
        assert_eq!(partial.scale, Vec2::ONE);
        assert_eq!(partial.src, Some(SourceRect::new(0.0, 0.0, 14.0, 18.0)));
        assert_close(partial.size.x, 14.0, "140 partial width");
        assert_eq!(p140[7].texture, "R");
        assert!(p140[7].src.is_none());
        assert_strip_spans(&p140, 140.0, 18.0);

        // 178 = 18 (L) + 7 * 18 (C) + 16 (clipped C) + 18 (R)
        let p178 = layout_tile_strip(l, c, r, Vec2::new(178.0, 18.0), Vec2::ZERO);
        assert_eq!(p178.len(), 10);
        assert_eq!(p178[0].texture, "L");
        for piece in &p178[1..8] {
            assert_eq!(piece.texture, "C");
            assert!(piece.src.is_none());
        }
        let partial = p178[8];
        assert_eq!(partial.texture, "C");
        assert_eq!(partial.scale, Vec2::ONE);
        assert_eq!(partial.src, Some(SourceRect::new(0.0, 0.0, 16.0, 18.0)));
        assert_close(partial.size.x, 16.0, "178 partial width");
        assert_eq!(p178[9].texture, "R");
        assert_strip_spans(&p178, 178.0, 18.0);
    }

    #[test]
    fn tile_strip_caps_only_no_caps_and_narrow_clipping() {
        let l = Some(tile("L", 18.0, 18.0));
        let c = Some(tile("C", 18.0, 18.0));
        let r = Some(tile("R", 18.0, 18.0));

        // Width equals caps only: center omitted cleanly.
        let caps_fit = layout_tile_strip(l, c, r, Vec2::new(36.0, 18.0), Vec2::ZERO);
        assert_eq!(caps_fit.len(), 2);
        assert_eq!(caps_fit[0].texture, "L");
        assert!(caps_fit[0].src.is_none());
        assert_eq!(caps_fit[1].texture, "R");
        assert!(caps_fit[1].src.is_none());
        assert_strip_spans(&caps_fit, 36.0, 18.0);

        // Narrower than caps: split cleanly without overlap, preserving outer edges.
        let narrow = layout_tile_strip(l, c, r, Vec2::new(24.0, 18.0), Vec2::ZERO);
        assert_eq!(narrow.len(), 2);
        assert_eq!(narrow[0].texture, "L");
        assert_eq!(narrow[0].src, Some(SourceRect::new(0.0, 0.0, 12.0, 18.0)));
        assert_eq!(narrow[1].texture, "R");
        assert_eq!(narrow[1].src, Some(SourceRect::new(6.0, 0.0, 12.0, 18.0)));
        assert_strip_spans(&narrow, 24.0, 18.0);

        // Single right cap narrower than cap width clips from its right edge.
        let right_only = layout_tile_strip(None, None, r, Vec2::new(10.0, 18.0), Vec2::ZERO);
        assert_eq!(right_only.len(), 1);
        assert_eq!(right_only[0].src, Some(SourceRect::new(8.0, 0.0, 10.0, 18.0)));
        assert_strip_spans(&right_only, 10.0, 18.0);

        // No caps: center tiles span the entire strip width.
        let center_only = layout_tile_strip(None, c, None, Vec2::new(40.0, 18.0), Vec2::ZERO);
        assert_eq!(center_only.len(), 3);
        assert!(center_only[0].src.is_none());
        assert!(center_only[1].src.is_none());
        assert_eq!(
            center_only[2].src,
            Some(SourceRect::new(0.0, 0.0, 4.0, 18.0))
        );
        assert_strip_spans(&center_only, 40.0, 18.0);
    }

    #[test]
    fn tile_strip_uniform_scaling_explicit_tile_size_and_guards() {
        let l = Some(tile("L", 18.0, 18.0));
        let c = Some(tile("C", 18.0, 18.0));
        let r = Some(tile("R", 18.0, 18.0));

        // 2x strip height with tile_size (0, 0) scales tiles uniformly to 36x36.
        // 140 = 36 (L) + 36 (C) + 32 (clipped C -> 16 source px * 2) + 36 (R)
        let scaled = layout_tile_strip(l, c, r, Vec2::new(140.0, 36.0), Vec2::ZERO);
        assert_eq!(scaled.len(), 4);
        assert_eq!(scaled[0].scale, Vec2::splat(2.0));
        assert_eq!(scaled[2].src, Some(SourceRect::new(0.0, 0.0, 16.0, 18.0)));
        assert_eq!(scaled[2].scale, Vec2::splat(2.0));
        assert_strip_spans(&scaled, 140.0, 36.0);

        // Zero size falls back to native widths/heights (18 + 18 + 18 = 54).
        let native = layout_tile_strip(l, c, r, Vec2::ZERO, Vec2::ZERO);
        assert_eq!(native.len(), 3);
        assert_strip_spans(&native, 54.0, 18.0);

        // Explicit tile_size overrides drawn tile width/height when size.y is 0.
        let custom = layout_tile_strip(l, c, r, Vec2::new(90.0, 0.0), Vec2::new(24.0, 12.0));
        assert_eq!(custom.len(), 4); // 24 (L) + 24 (C) + 18 (clipped C) + 24 (R)
        assert_close(custom[2].size.x, 18.0, "custom partial width");
        assert_eq!(
            custom[2].src,
            Some(SourceRect::new(0.0, 0.0, 13.5, 18.0))
        );
        assert_strip_spans(&custom, 90.0, 12.0);

        // Degenerate inputs emit nothing.
        assert!(layout_tile_strip::<&str>(None, None, None, Vec2::new(100.0, 18.0), Vec2::ZERO).is_empty());
        assert!(layout_tile_strip(l, c, r, Vec2::new(-10.0, 18.0), Vec2::ZERO).is_empty());
        assert!(layout_tile_strip(l, c, r, Vec2::new(f32::NAN, 18.0), Vec2::ZERO).is_empty());
    }
}
