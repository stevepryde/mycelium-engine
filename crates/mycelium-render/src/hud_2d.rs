//! Screen-space `sgl-2d` HUD & crisp TTF text overlay compositor over 3D frames (`REN-1`, `REN-11`, `ARCH-4`).
//!
//! Composites `Sprite2d` (`screen_space == true`) and `Text2d` (`screen_space == true`) entities
//! plus optional Director Mode UI chrome directly onto a 3D frame's target view using
//! `LoadOp::Load` on the same `wgpu::CommandEncoder` with exact `View::output_encodes_srgb()`
//! color-space parity.

use std::fmt::Write as _;
use std::path::PathBuf;

use glam::{Mat4, Vec2};
use mycelium_api::{
    Component, Sprite2d, TEXT_ALIGN_CENTER, TEXT_ALIGN_RIGHT, Text2d, Transform2d, WorldHost,
};
use mycelium_ecs::World;
use mycelium_schema::{AssetId, ComponentId, EntityFlags, SymbolId};
use rustc_hash::{FxHashMap, FxHashSet};
use sgl_2d::assets::{Assets, Handle, Texture};
use sgl_2d::canvas::sprite::SpritePass;
use sgl_2d::canvas::text::{HAlign, TextChannel, TextRenderer, TextStyle, VAlign};
use sgl_2d::canvas::{
    Camera, DrawList, LightingSpace, Rect, Shape, SpriteInstance, WorldUnits, srgb_to_linear,
};

use crate::asset_source::{AssetRevision, AssetSource};

/// Bundled SIL OFL 1.1 default HUD typeface (`IBM Plex Sans Regular`).
pub const DEFAULT_HUD_FONT_TTF: &[u8] = include_bytes!("../assets/IBMPlexSans-Regular.ttf");

/// Whether CPU-side sRGB-to-linear conversion is required before encoding `SpritePass` onto
/// `target_format` given `sgl_3d::View::output_encodes_srgb()` (`REN-1`).
///
/// - `(Rgba8Unorm | Bgra8Unorm, output_encodes_srgb = true)` -> `false` (direct gamma match).
/// - `(Rgba8UnormSrgb | Bgra8UnormSrgb, output_encodes_srgb = false)` -> `false` (`TARGET_SRGB` in shader).
/// - `(Rgba16Float / linear non-sRGB target, output_encodes_srgb = false)` -> `true` (convert RGB on CPU).
#[must_use]
pub fn hud_needs_cpu_srgb_to_linear(
    target_format: wgpu::TextureFormat,
    output_encodes_srgb: bool,
) -> bool {
    !output_encodes_srgb && !target_format.is_srgb()
}

/// Adjust one straight-alpha sRGB color to match the target surface/view color space (`REN-1`).
#[must_use]
pub fn adjust_hud_color_for_view(
    color: [f32; 4],
    target_format: wgpu::TextureFormat,
    output_encodes_srgb: bool,
) -> [f32; 4] {
    if hud_needs_cpu_srgb_to_linear(target_format, output_encodes_srgb) {
        [
            srgb_to_linear(color[0]),
            srgb_to_linear(color[1]),
            srgb_to_linear(color[2]),
            color[3],
        ]
    } else {
        color
    }
}

/// Convert RGB channels of every screen-channel `SpriteInstance` (fill, underlay, shape border)
/// from sRGB to linear in place while preserving straight alpha.
pub fn convert_screen_colors_srgb_to_linear(screen: &mut [SpriteInstance]) {
    for inst in screen {
        inst.color[0] = srgb_to_linear(inst.color[0]);
        inst.color[1] = srgb_to_linear(inst.color[1]);
        inst.color[2] = srgb_to_linear(inst.color[2]);
        if let Some(underlay) = &mut inst.underlay {
            underlay.color[0] = srgb_to_linear(underlay.color[0]);
            underlay.color[1] = srgb_to_linear(underlay.color[1]);
            underlay.color[2] = srgb_to_linear(underlay.color[2]);
        }
        if let Some(shape) = &mut inst.shape {
            shape.border_color[0] = srgb_to_linear(shape.border_color[0]);
            shape.border_color[1] = srgb_to_linear(shape.border_color[1]);
            shape.border_color[2] = srgb_to_linear(shape.border_color[2]);
        }
    }
}

/// Encode `draw_list.screen` over an already-rendered target texture using `LoadOp::Load` on the
/// caller's `CommandEncoder` (`REN-1`).
#[allow(clippy::too_many_arguments)]
pub fn encode_overlay_on_encoder(
    pass: &mut SpritePass,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder,
    target_view: &wgpu::TextureView,
    target_format: wgpu::TextureFormat,
    output_encodes_srgb: bool,
    physical_size: (u32, u32),
    device_scale: f32,
    draw_list: &mut DrawList,
) {
    if draw_list.screen.is_empty() {
        return;
    }
    draw_list.sort();
    if hud_needs_cpu_srgb_to_linear(target_format, output_encodes_srgb) {
        convert_screen_colors_srgb_to_linear(&mut draw_list.screen);
    }
    let ui_scale = device_scale.max(0.25);
    let logical_size = Vec2::new(physical_size.0 as f32, physical_size.1 as f32) / ui_scale;
    let screen_vp = Camera::screen_view_proj_size(logical_size);
    pass.prepare(
        device,
        queue,
        draw_list,
        Mat4::IDENTITY,
        WorldUnits::default(),
        screen_vp,
        physical_size,
        ui_scale,
    );
    let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("mycelium sgl-2d hud overlay"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target_view,
            resolve_target: None,
            depth_slice: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.draw_screen(&mut rpass);
}

#[derive(Clone, Copy, Debug)]
struct LoadedSpriteTex {
    handle: Handle<Texture>,
    size: Vec2,
    revision: AssetRevision,
    dirty: bool,
}

struct CustomFontSlot {
    renderer: TextRenderer,
    revision: AssetRevision,
    dirty: bool,
    used_this_frame: bool,
}

#[derive(Default)]
struct HudCompIds {
    transform_2d: Option<ComponentId>,
    sprite_2d: Option<ComponentId>,
    text_2d: Option<ComponentId>,
}

struct FontRendererSet {
    default_text: TextRenderer,
    custom_fonts: FxHashMap<AssetId, CustomFontSlot>,
    missing_fonts: FxHashMap<AssetId, (AssetRevision, bool)>,
}

impl FontRendererSet {
    fn new() -> Self {
        let default_text =
            TextRenderer::new(DEFAULT_HUD_FONT_TTF).expect("bundled IBM Plex Sans TTF must parse");
        Self {
            default_text,
            custom_fonts: FxHashMap::default(),
            missing_fonts: FxHashMap::default(),
        }
    }

    fn mark_dirty(&mut self, dirty: &[AssetId]) {
        for &id in dirty {
            self.missing_fonts.remove(&id);
            if let Some(slot) = self.custom_fonts.get_mut(&id) {
                slot.dirty = true;
            }
        }
    }

    fn prepare_frame(&mut self, ui_scale: f32) {
        self.default_text.set_pixel_scale(ui_scale);
        for slot in self.custom_fonts.values_mut() {
            slot.used_this_frame = false;
            slot.renderer.set_pixel_scale(ui_scale);
        }
    }

    fn ensure_font(
        &mut self,
        id: AssetId,
        ui_scale: f32,
        asset_source: &mut AssetSource,
    ) -> (&mut TextRenderer, bool) {
        let rev = asset_source.revision(id);
        if self
            .custom_fonts
            .get(&id)
            .is_some_and(|slot| !slot.dirty && slot.revision == rev)
        {
            let slot = self.custom_fonts.get_mut(&id).expect("checked");
            slot.used_this_frame = true;
            return (&mut slot.renderer, false);
        }

        let has_path = asset_source.resolve_path(id).is_some();
        if self.missing_fonts.get(&id) == Some(&(rev, has_path)) {
            if let Some(slot) = self.custom_fonts.get_mut(&id) {
                slot.used_this_frame = true;
                return (&mut slot.renderer, false);
            }
            return (&mut self.default_text, true);
        }

        let parsed = match asset_source.load_bytes(id) {
            Ok(bytes) => match TextRenderer::new(bytes.as_slice()) {
                Ok(mut renderer) => {
                    renderer.set_pixel_scale(ui_scale);
                    Ok(renderer)
                }
                Err(err) => Err(format!("invalid TTF font {id:?}: {err}")),
            },
            Err(err) => Err(format!("failed loading HUD font {id:?}: {err}")),
        };
        let loaded_rev = asset_source.revision(id);

        match parsed {
            Ok(renderer) => {
                self.missing_fonts.remove(&id);
                self.custom_fonts.insert(
                    id,
                    CustomFontSlot {
                        renderer,
                        revision: loaded_rev,
                        dirty: false,
                        used_this_frame: true,
                    },
                );
                let slot = self.custom_fonts.get_mut(&id).expect("just inserted");
                (&mut slot.renderer, false)
            }
            Err(msg) => {
                log::warn!("{msg}");
                self.missing_fonts.insert(id, (loaded_rev, has_path));
                if let Some(slot) = self.custom_fonts.get_mut(&id) {
                    slot.dirty = false;
                    slot.used_this_frame = true;
                    (&mut slot.renderer, false)
                } else {
                    (&mut self.default_text, true)
                }
            }
        }
    }
}

/// Isolated `sgl-2d` screen-space HUD compositor supporting primary surface/offscreen views,
/// Director Mode UI layering, and independent `AgentView` HUD rendering without buffer overwrite.
pub struct Hud2dCompositor {
    primary_pass: SpritePass,
    primary_format: wgpu::TextureFormat,
    offscreen_rgba8_pass: Option<SpritePass>,
    uploaded_handles: Vec<Handle<Texture>>,
    uploaded_set: FxHashSet<Handle<Texture>>,
    pub(crate) show_game_hud: bool,
    /// Dedicated font set for primary Game HUD (max one `end_frame` per `queue.submit`).
    primary_fonts: FontRendererSet,
    /// Isolated font set for `AgentView` `include_hud` at 1.0x scale (lazily initialized).
    agent_fonts: Option<FontRendererSet>,
    /// Dedicated `TextRenderer` for Director Mode UI overlay (never collides with Game HUD).
    director_text: TextRenderer,
    textures: FxHashMap<AssetId, LoadedSpriteTex>,
    missing_textures: FxHashMap<AssetId, (AssetRevision, bool)>,
    pub director_draw_list: DrawList,
    pub agent_draw_list: DrawList,
    loading_status_buf: String,
    comp_ids: HudCompIds,
}

impl Hud2dCompositor {
    /// Construct a new HUD compositor targeting `primary_format` and registering `white_tex_2d`.
    #[must_use]
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        primary_format: wgpu::TextureFormat,
        assets_2d: &Assets<Texture>,
        white_tex_2d: Handle<Texture>,
    ) -> Self {
        let mut primary_pass = SpritePass::new(
            device,
            queue,
            wgpu::TextureFormat::Rgba8Unorm,
            primary_format,
            LightingSpace::Gamma,
        );
        let mut uploaded_handles = Vec::new();
        let mut uploaded_set = FxHashSet::default();
        if let Some(tex) = assets_2d.get(white_tex_2d) {
            if let Err(err) = primary_pass.upload(device, queue, white_tex_2d, tex) {
                log::warn!("failed uploading white HUD texture: {err}");
            } else if uploaded_set.insert(white_tex_2d) {
                uploaded_handles.push(white_tex_2d);
            }
        }
        let primary_fonts = FontRendererSet::new();
        let director_text =
            TextRenderer::new(DEFAULT_HUD_FONT_TTF).expect("bundled IBM Plex Sans TTF must parse");
        Self {
            primary_pass,
            primary_format,
            offscreen_rgba8_pass: None,
            uploaded_handles,
            uploaded_set,
            show_game_hud: true,
            primary_fonts,
            agent_fonts: None,
            director_text,
            textures: FxHashMap::default(),
            missing_textures: FxHashMap::default(),
            director_draw_list: DrawList::new(),
            agent_draw_list: DrawList::new(),
            loading_status_buf: String::with_capacity(192),
            comp_ids: HudCompIds::default(),
        }
    }

    /// Texture format configured for the primary overlay `SpritePass`.
    #[must_use]
    pub const fn primary_format(&self) -> wgpu::TextureFormat {
        self.primary_format
    }

    /// Mark hot-reloaded asset IDs dirty so textures and custom fonts reload on the next HUD frame,
    /// clearing any negative caches (`PROJ-4`, `REN-7`).
    pub fn mark_dirty(&mut self, dirty: &[AssetId]) {
        for &id in dirty {
            self.missing_textures.remove(&id);
            if let Some(slot) = self.textures.get_mut(&id) {
                slot.dirty = true;
            }
        }
        self.primary_fonts.mark_dirty(dirty);
        if let Some(agent_fonts) = self.agent_fonts.as_mut() {
            agent_fonts.mark_dirty(dirty);
        }
    }

    /// Upload or replace `handle` on the primary pass (and the offscreen `Rgba8Unorm` pass if initialized).
    pub fn upload_handle(
        &mut self,
        handle: Handle<Texture>,
        assets_2d: &Assets<Texture>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) {
        upload_handles_to_passes(
            &[handle],
            &mut self.primary_pass,
            &mut self.offscreen_rgba8_pass,
            &mut self.uploaded_handles,
            &mut self.uploaded_set,
            assets_2d,
            device,
            queue,
        );
    }

    /// Lazily create the secondary `Rgba8Unorm` `SpritePass` (for `AgentView` or non-`Rgba8` primary
    /// bridges rendering offscreen) and sync all previously uploaded texture handles into it.
    pub fn ensure_offscreen_rgba8_pass(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets_2d: &Assets<Texture>,
    ) {
        if self.offscreen_rgba8_pass.is_some() {
            return;
        }
        let mut pass = SpritePass::new(
            device,
            queue,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Rgba8Unorm,
            LightingSpace::Gamma,
        );
        for &handle in &self.uploaded_handles {
            if let Some(tex) = assets_2d.get(handle)
                && let Err(err) = pass.upload(device, queue, handle, tex)
            {
                log::warn!("failed syncing HUD texture handle to offscreen pass: {err}");
            }
        }
        self.offscreen_rgba8_pass = Some(pass);
    }

    /// Extract all visible screen-space `Sprite2d` and `Text2d` entities from `world` into `draw_list`
    /// with crisp physical-pixel glyph scaling and zero steady-state heap allocations (`ARCH-4`).
    #[allow(clippy::too_many_arguments)]
    pub fn extract_game_hud(
        &mut self,
        world: &World,
        asset_source: &mut AssetSource,
        assets_2d: &mut Assets<Texture>,
        white_tex_2d: Handle<Texture>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        device_scale: f32,
        draw_list: &mut DrawList,
    ) {
        self.extract_game_hud_with_fonts(
            false,
            false,
            world,
            asset_source,
            assets_2d,
            white_tex_2d,
            device,
            queue,
            device_scale,
            draw_list,
        );
    }

    /// Extract all visible 2D-only game `Sprite2d` and `Text2d` entities (both screen-space and
    /// world-space matching `sgl_2d::canvas::Camera::new`) into `draw_list` (`ARCH-10`, `ARCH-4`).
    #[allow(clippy::too_many_arguments)]
    pub fn extract_game_2d_surface(
        &mut self,
        world: &World,
        asset_source: &mut AssetSource,
        assets_2d: &mut Assets<Texture>,
        white_tex_2d: Handle<Texture>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        device_scale: f32,
        draw_list: &mut DrawList,
    ) {
        self.extract_game_hud_with_fonts(
            false,
            true,
            world,
            asset_source,
            assets_2d,
            white_tex_2d,
            device,
            queue,
            device_scale,
            draw_list,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_game_hud_with_fonts(
        &mut self,
        use_agent_fonts: bool,
        include_world_2d: bool,
        world: &World,
        asset_source: &mut AssetSource,
        assets_2d: &mut Assets<Texture>,
        white_tex_2d: Handle<Texture>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        device_scale: f32,
        draw_list: &mut DrawList,
    ) {
        draw_list.clear();
        // This switch only affects the primary screen layer. Keep world-space
        // sprites in 2D games, Director chrome and opted-in AgentView HUDs.
        let include_screen = use_agent_fonts || self.show_game_hud;
        if !include_screen && !include_world_2d {
            return;
        }
        let ui_scale = device_scale.max(0.25);

        if self.comp_ids.transform_2d.is_none() {
            self.comp_ids.transform_2d = world.component_id_by_slug(Transform2d::SCHEMA.slug);
        }
        if self.comp_ids.sprite_2d.is_none() {
            self.comp_ids.sprite_2d = world.component_id_by_slug(Sprite2d::SCHEMA.slug);
        }
        if self.comp_ids.text_2d.is_none() {
            self.comp_ids.text_2d = world.component_id_by_slug(Text2d::SCHEMA.slug);
        }

        let Some(t2d_cid) = self.comp_ids.transform_2d else {
            return;
        };

        // 1. Screen-space `Sprite2d` entities.
        if let Some(sprite_cid) = self.comp_ids.sprite_2d {
            let required = [sprite_cid, t2d_cid];
            let sp_sz = Sprite2d::SCHEMA.size;
            let tr_sz = Transform2d::SCHEMA.size;
            world.for_each_read_pages(&required, &[], &mut |entities, cols| {
                for (row, &eid) in entities.iter().enumerate() {
                    if !world
                        .entities()
                        .get(eid)
                        .is_some_and(|s| s.flags.contains(EntityFlags::VISIBLE))
                    {
                        continue;
                    }
                    let sp =
                        Sprite2d::read_component_bytes(&cols[0][row * sp_sz..(row + 1) * sp_sz]);
                    if !sp.visible
                        || (sp.screen_space && !include_screen)
                        || (!sp.screen_space && !include_world_2d)
                    {
                        continue;
                    }
                    let tr =
                        Transform2d::read_component_bytes(&cols[1][row * tr_sz..(row + 1) * tr_sz]);
                    let pos = tr.position;

                    let (handle, scale) = if sp.texture.is_none() {
                        (white_tex_2d, sp.size * tr.scale)
                    } else if let Some((tex_handle, tex_size)) =
                        self.ensure_texture(sp.texture, asset_source, assets_2d, device, queue)
                    {
                        let desired = if sp.size == Vec2::ZERO {
                            tex_size * tr.scale
                        } else if sp.size.x <= 0.0 || sp.size.y <= 0.0 {
                            continue;
                        } else {
                            sp.size * tr.scale
                        };
                        (tex_handle, desired / tex_size.max(Vec2::ONE))
                    } else {
                        continue;
                    };

                    let mut inst = SpriteInstance::new(handle, pos);
                    inst.scale = scale;
                    inst.rot = tr.rotation;
                    inst.z = tr.z_order;
                    inst.color = sp.color.to_array();
                    draw_list.push_screen(inst);
                }
            });
        }

        // 2. Screen-space `Text2d` entities.
        if let Some(text_cid) = self.comp_ids.text_2d {
            let fonts = if use_agent_fonts {
                self.agent_fonts.get_or_insert_with(FontRendererSet::new)
            } else {
                &mut self.primary_fonts
            };
            fonts.prepare_frame(ui_scale);

            let required = [text_cid, t2d_cid];
            let txt_sz = Text2d::SCHEMA.size;
            let tr_sz = Transform2d::SCHEMA.size;
            let mut any_default_text = false;
            world.for_each_read_pages(&required, &[], &mut |entities, cols| {
                for (row, &eid) in entities.iter().enumerate() {
                    if !world
                        .entities()
                        .get(eid)
                        .is_some_and(|s| s.flags.contains(EntityFlags::VISIBLE))
                    {
                        continue;
                    }
                    let t2d =
                        Text2d::read_component_bytes(&cols[0][row * txt_sz..(row + 1) * txt_sz]);
                    if !t2d.visible
                        || (t2d.screen_space && !include_screen)
                        || (!t2d.screen_space && !include_world_2d)
                        || t2d.text == SymbolId::EMPTY
                        || !t2d.font_size.is_finite()
                        || t2d.font_size <= 0.0
                    {
                        continue;
                    }
                    let Some(label) = world.arena().resolve_symbol(t2d.text) else {
                        continue;
                    };
                    if label.is_empty() {
                        continue;
                    }
                    let tr =
                        Transform2d::read_component_bytes(&cols[1][row * tr_sz..(row + 1) * tr_sz]);
                    let pos = tr.position;
                    let px = if (tr.scale.y - 1.0).abs() <= 1e-6 {
                        t2d.font_size
                    } else {
                        t2d.font_size * tr.scale.y.abs()
                    };
                    if !px.is_finite() || px <= 0.0 {
                        continue;
                    }
                    let style = TextStyle::new(px, t2d.color.to_array());

                    let renderer = if t2d.font.is_none() {
                        any_default_text = true;
                        &mut fonts.default_text
                    } else {
                        let (r, fell_back) = fonts.ensure_font(t2d.font, ui_scale, asset_source);
                        if fell_back {
                            any_default_text = true;
                        }
                        r
                    };

                    if tr.rotation == 0.0 {
                        if t2d.align == TEXT_ALIGN_CENTER || t2d.align == TEXT_ALIGN_RIGHT {
                            let h_align = if t2d.align == TEXT_ALIGN_CENTER {
                                HAlign::Center
                            } else {
                                HAlign::Right
                            };
                            renderer.draw_in_rect(
                                label,
                                Rect::new(pos.x, pos.y, 0.0, 0.0),
                                h_align,
                                VAlign::Top,
                                &style,
                                tr.z_order,
                                TextChannel::Screen,
                            );
                        } else {
                            renderer.draw(label, pos, &style, tr.z_order, TextChannel::Screen);
                        }
                    } else {
                        let x_off = match t2d.align {
                            TEXT_ALIGN_CENTER => -renderer.measure(label, px).x * 0.5,
                            TEXT_ALIGN_RIGHT => -renderer.measure(label, px).x,
                            _ => 0.0,
                        };
                        renderer.draw_rotated(
                            label,
                            Vec2::new(pos.x + x_off, pos.y),
                            pos,
                            tr.rotation,
                            &style,
                            tr.z_order,
                            TextChannel::Screen,
                        );
                    }
                }
            });

            if any_default_text {
                let dirty = fonts.default_text.end_frame(assets_2d, draw_list);
                if !dirty.is_empty() {
                    upload_handles_to_passes(
                        dirty,
                        &mut self.primary_pass,
                        &mut self.offscreen_rgba8_pass,
                        &mut self.uploaded_handles,
                        &mut self.uploaded_set,
                        assets_2d,
                        device,
                        queue,
                    );
                }
            }
            for slot in fonts.custom_fonts.values_mut() {
                if !slot.used_this_frame {
                    continue;
                }
                let dirty = slot.renderer.end_frame(assets_2d, draw_list);
                if !dirty.is_empty() {
                    upload_handles_to_passes(
                        dirty,
                        &mut self.primary_pass,
                        &mut self.offscreen_rgba8_pass,
                        &mut self.uploaded_handles,
                        &mut self.uploaded_set,
                        assets_2d,
                        device,
                        queue,
                    );
                }
            }
        }
    }

    /// Extract Game HUD (never Director Mode UI) into `self.agent_draw_list` for `AgentView`,
    /// using an isolated `FontRendererSet` so its `TextRenderer::end_frame` never evicts primary
    /// HUD or Director glyph atlas pages prior to `queue.submit`.
    #[allow(clippy::too_many_arguments)]
    pub fn extract_game_hud_for_agent(
        &mut self,
        world: &World,
        asset_source: &mut AssetSource,
        assets_2d: &mut Assets<Texture>,
        white_tex_2d: Handle<Texture>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) {
        let mut list = std::mem::take(&mut self.agent_draw_list);
        self.extract_game_hud_with_fonts(
            true,
            false,
            world,
            asset_source,
            assets_2d,
            white_tex_2d,
            device,
            queue,
            1.0,
            &mut list,
        );
        self.agent_draw_list = list;
    }

    /// Build Director Mode overlay commands into `self.director_draw_list` using the compositor's
    /// dedicated Director `TextRenderer`, uploading any dirty glyph pages immediately.
    pub fn prepare_director_overlay(
        &mut self,
        device_scale: f32,
        assets_2d: &mut Assets<Texture>,
        white_tex_2d: Handle<Texture>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        build: impl FnOnce(&mut TextRenderer, &mut DrawList, Handle<Texture>),
    ) {
        self.director_draw_list.clear();
        self.director_text.set_pixel_scale(device_scale.max(0.25));
        build(
            &mut self.director_text,
            &mut self.director_draw_list,
            white_tex_2d,
        );
        let dirty = self
            .director_text
            .end_frame(assets_2d, &mut self.director_draw_list);
        if !dirty.is_empty() {
            upload_handles_to_passes(
                dirty,
                &mut self.primary_pass,
                &mut self.offscreen_rgba8_pass,
                &mut self.uploaded_handles,
                &mut self.uploaded_set,
                assets_2d,
                device,
                queue,
            );
        }
        // Upload any custom texture handles referenced by Director overlays (e.g. AgentView PiP).
        for inst in &self.director_draw_list.screen {
            if !self.primary_pass.has_texture(inst.texture) {
                upload_handles_to_passes(
                    &[inst.texture],
                    &mut self.primary_pass,
                    &mut self.offscreen_rgba8_pass,
                    &mut self.uploaded_handles,
                    &mut self.uploaded_set,
                    assets_2d,
                    device,
                    queue,
                );
            }
        }
    }

    /// Append any queued Director Mode UI commands strictly above `target`'s Game HUD z-range
    /// and clear `self.director_draw_list` (retaining capacity for zero steady-state allocations).
    pub fn append_director_overlay_into(&mut self, target: &mut DrawList) {
        if self.director_draw_list.screen.is_empty() {
            return;
        }
        let max_game_z = target
            .screen
            .iter()
            .map(|s| s.z)
            .filter(|z| z.is_finite())
            .fold(0.0_f32, f32::max);
        let min_director_z = self
            .director_draw_list
            .screen
            .iter()
            .map(|s| s.z)
            .filter(|z| z.is_finite())
            .fold(0.0_f32, f32::min);
        let z_base = max_game_z - min_director_z + 1024.0;
        for mut inst in self.director_draw_list.screen.drain(..) {
            inst.z += z_base;
            target.push_screen(inst);
        }
    }

    /// Populate `draw_list.screen` with the paced shader-compilation progress overlay using
    /// `self.loading_status_buf` for zero steady-state heap allocations (`D-25`, `ARCH-4`).
    #[allow(clippy::too_many_arguments)]
    pub fn build_loading_overlay(
        &mut self,
        assets_2d: &mut Assets<Texture>,
        white_tex_2d: Handle<Texture>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        physical_size: (u32, u32),
        device_scale: f32,
        completed: usize,
        total: usize,
        last_label: Option<&str>,
        draw_list: &mut DrawList,
    ) {
        draw_list.clear();
        let ui_scale = device_scale.max(0.25);
        let logical =
            Vec2::new(physical_size.0.max(1) as f32, physical_size.1.max(1) as f32) / ui_scale;
        let center = logical * 0.5;
        let track_w = 320.0_f32.min((logical.x - 32.0).max(48.0));
        let track_h = 8.0_f32;
        let denom = total.max(1);
        let clamped_completed = completed.min(denom);
        let fraction = if total == 0 {
            0.15
        } else {
            (clamped_completed as f32 / denom as f32).clamp(0.0, 1.0)
        };
        let fill_w = (track_w * fraction).clamp(12.0_f32.min(track_w), track_w);

        let pill = Shape {
            radius: 4.0,
            border: 0.0,
            border_color: [0.0; 4],
        };
        let mut track = SpriteInstance::new(white_tex_2d, center);
        track.scale = Vec2::new(track_w, track_h);
        track.color = [
            0x1e as f32 / 255.0,
            0x26 as f32 / 255.0,
            0x36 as f32 / 255.0,
            1.0,
        ];
        track.z = 1.0;
        track.shape = Some(pill);
        draw_list.push_screen(track);

        let fill_center = Vec2::new(center.x - (track_w - fill_w) * 0.5, center.y);
        let mut fill = SpriteInstance::new(white_tex_2d, fill_center);
        fill.scale = Vec2::new(fill_w, track_h);
        fill.color = [
            0x4c as f32 / 255.0,
            0xc9 as f32 / 255.0,
            0xf0 as f32 / 255.0,
            1.0,
        ];
        fill.z = 2.0;
        fill.shape = Some(pill);
        draw_list.push_screen(fill);

        self.primary_fonts.default_text.set_pixel_scale(ui_scale);
        let title_style = TextStyle::new(
            15.0,
            [
                0xe2 as f32 / 255.0,
                0xe8 as f32 / 255.0,
                0xf0 as f32 / 255.0,
                1.0,
            ],
        );
        self.primary_fonts.default_text.draw_in_rect(
            "Compiling WebGPU pipelines…",
            Rect::new(center.x, center.y - 30.0, 0.0, 0.0),
            HAlign::Center,
            VAlign::Top,
            &title_style,
            3.0,
            TextChannel::Screen,
        );

        self.loading_status_buf.clear();
        if let Some(label) = last_label.filter(|s| !s.is_empty()) {
            let trimmed = truncate_utf8_prefix(label, 64);
            let _ = write!(
                &mut self.loading_status_buf,
                "{clamped_completed} / {total}  •  {trimmed}"
            );
        } else {
            let _ = write!(
                &mut self.loading_status_buf,
                "{clamped_completed} / {total}"
            );
        }
        let sub_style = TextStyle::new(
            12.0,
            [
                0x94 as f32 / 255.0,
                0xa3 as f32 / 255.0,
                0xb8 as f32 / 255.0,
                1.0,
            ],
        );
        self.primary_fonts.default_text.draw_in_rect(
            &self.loading_status_buf,
            Rect::new(center.x, center.y + 14.0, 0.0, 0.0),
            HAlign::Center,
            VAlign::Top,
            &sub_style,
            3.0,
            TextChannel::Screen,
        );

        let dirty = self
            .primary_fonts
            .default_text
            .end_frame(assets_2d, draw_list);
        if !dirty.is_empty() {
            upload_handles_to_passes(
                dirty,
                &mut self.primary_pass,
                &mut self.offscreen_rgba8_pass,
                &mut self.uploaded_handles,
                &mut self.uploaded_set,
                assets_2d,
                device,
                queue,
            );
        }
    }

    /// Encode the visual `sgl-2d` pipeline-compilation loading overlay onto `target_view` using
    /// `LoadOp::Load` on the caller's `CommandEncoder` (`D-25`, `REN-8`).
    #[allow(clippy::too_many_arguments)]
    pub fn encode_loading_overlay(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets_2d: &mut Assets<Texture>,
        white_tex_2d: Handle<Texture>,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        output_encodes_srgb: bool,
        physical_size: (u32, u32),
        device_scale: f32,
        completed: usize,
        total: usize,
        last_label: Option<&str>,
        draw_list: &mut DrawList,
    ) {
        self.build_loading_overlay(
            assets_2d,
            white_tex_2d,
            device,
            queue,
            physical_size,
            device_scale,
            completed,
            total,
            last_label,
            draw_list,
        );
        self.encode_primary_overlay(
            device,
            queue,
            encoder,
            target_view,
            output_encodes_srgb,
            physical_size,
            device_scale,
            draw_list,
        );
    }

    /// Encode `draw_list.screen` onto the primary target using `self.primary_pass`.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_primary_overlay(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        output_encodes_srgb: bool,
        physical_size: (u32, u32),
        device_scale: f32,
        draw_list: &mut DrawList,
    ) {
        encode_overlay_on_encoder(
            &mut self.primary_pass,
            device,
            queue,
            encoder,
            target_view,
            self.primary_format,
            output_encodes_srgb,
            physical_size,
            device_scale,
            draw_list,
        );
    }

    /// Encode `draw_list.screen` onto an `Rgba8Unorm` offscreen target (used by single-view
    /// `render_offscreen_rgba8_async`; reuses `primary_pass` when `primary_format == Rgba8Unorm`).
    #[allow(clippy::too_many_arguments)]
    pub fn encode_offscreen_rgba8_overlay(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets_2d: &Assets<Texture>,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        output_encodes_srgb: bool,
        physical_size: (u32, u32),
        device_scale: f32,
        draw_list: &mut DrawList,
    ) {
        if draw_list.screen.is_empty() {
            return;
        }
        if self.primary_format == wgpu::TextureFormat::Rgba8Unorm {
            encode_overlay_on_encoder(
                &mut self.primary_pass,
                device,
                queue,
                encoder,
                target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                output_encodes_srgb,
                physical_size,
                device_scale,
                draw_list,
            );
        } else {
            self.ensure_offscreen_rgba8_pass(device, queue, assets_2d);
            let pass = self.offscreen_rgba8_pass.as_mut().expect("ensured above");
            encode_overlay_on_encoder(
                pass,
                device,
                queue,
                encoder,
                target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                output_encodes_srgb,
                physical_size,
                device_scale,
                draw_list,
            );
        }
    }

    /// Encode `self.agent_draw_list.screen` onto an `AgentView` `Rgba8Unorm` target using the
    /// dedicated `offscreen_rgba8_pass` so multi-view `[PrimaryView, AgentView]` frames never
    /// overwrite `primary_pass`'s uniform or instance buffers before `queue.submit`.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_agent_overlay(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets_2d: &Assets<Texture>,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        output_encodes_srgb: bool,
        physical_size: (u32, u32),
    ) {
        if self.agent_draw_list.screen.is_empty() {
            return;
        }
        self.ensure_offscreen_rgba8_pass(device, queue, assets_2d);
        let pass = self.offscreen_rgba8_pass.as_mut().expect("ensured above");
        encode_overlay_on_encoder(
            pass,
            device,
            queue,
            encoder,
            target_view,
            wgpu::TextureFormat::Rgba8Unorm,
            output_encodes_srgb,
            physical_size,
            1.0,
            &mut self.agent_draw_list,
        );
    }

    fn ensure_texture(
        &mut self,
        id: AssetId,
        asset_source: &mut AssetSource,
        assets_2d: &mut Assets<Texture>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Option<(Handle<Texture>, Vec2)> {
        let rev = asset_source.revision(id);
        if let Some(slot) = self.textures.get(&id)
            && !slot.dirty
            && slot.revision == rev
        {
            return Some((slot.handle, slot.size));
        }

        let has_path = asset_source.resolve_path(id).is_some();
        if self.missing_textures.get(&id) == Some(&(rev, has_path)) {
            return self.textures.get(&id).map(|s| (s.handle, s.size));
        }

        match asset_source.load_rgba8_image(id) {
            Ok(img) => {
                let loaded_rev = asset_source.revision(id);
                let (width, height) = img.dimensions();
                let size = Vec2::new(width as f32, height as f32);
                let tex = Texture {
                    width,
                    height,
                    rgba: img.into_raw(),
                };
                let handle =
                    assets_2d.insert(PathBuf::from(format!("mycelium://tex/{}", id.0)), tex);
                upload_handles_to_passes(
                    &[handle],
                    &mut self.primary_pass,
                    &mut self.offscreen_rgba8_pass,
                    &mut self.uploaded_handles,
                    &mut self.uploaded_set,
                    assets_2d,
                    device,
                    queue,
                );
                self.missing_textures.remove(&id);
                self.textures.insert(
                    id,
                    LoadedSpriteTex {
                        handle,
                        size,
                        revision: loaded_rev,
                        dirty: false,
                    },
                );
                Some((handle, size))
            }
            Err(err) => {
                log::warn!("failed loading HUD sprite texture {id:?}: {err}");
                let err_rev = asset_source.revision(id);
                self.missing_textures.insert(id, (err_rev, has_path));
                if let Some(slot) = self.textures.get_mut(&id) {
                    slot.dirty = false;
                }
                self.textures.get(&id).map(|s| (s.handle, s.size))
            }
        }
    }
}

#[inline]
fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[allow(clippy::too_many_arguments)]
fn upload_handles_to_passes(
    handles: &[Handle<Texture>],
    primary_pass: &mut SpritePass,
    offscreen_rgba8_pass: &mut Option<SpritePass>,
    uploaded_handles: &mut Vec<Handle<Texture>>,
    uploaded_set: &mut FxHashSet<Handle<Texture>>,
    assets_2d: &Assets<Texture>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) {
    for &handle in handles {
        let Some(tex) = assets_2d.get(handle) else {
            continue;
        };
        if let Err(err) = primary_pass.upload(device, queue, handle, tex) {
            log::warn!("failed uploading HUD texture to primary pass: {err}");
            continue;
        }
        if let Some(pass) = offscreen_rgba8_pass.as_mut()
            && let Err(err) = pass.upload(device, queue, handle, tex)
        {
            log::warn!("failed uploading HUD texture to offscreen pass: {err}");
        }
        if uploaded_set.insert(handle) {
            uploaded_handles.push(handle);
        }
    }
}
