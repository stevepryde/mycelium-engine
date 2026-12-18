//! PBR/ORM material kit registry (`.mat.ron`, stem auto-discovery, KTX2/PNG decoding,
//! OpenGL green-up normal validation, procedural fallbacks, and live hot-reload) (`PG-1`, `REN-4`).

use image::{Rgba, RgbaImage};
use mycelium_api::ChunkVisualMesh;
use mycelium_schema::{AssetId, normalize_asset_path};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use sgl_3d::asset::{
    Image as SglImage, Material as SglMaterial, MaterialTexture, Sampler, UvSet, UvTransform,
};
use sgl_3d::{AlphaMode, DetailProjection, MaterialId, MicroDetail, Scene, Wetness};

use crate::asset_source::{AssetOrigin, AssetSource};

// Every resident image chain shares one storage binding with geometry.
pub(crate) fn baseline_ray_storage(scene: &Scene, device: &wgpu::Device) -> bool {
    scene.ray_data() != sgl_3d::RayData::Disabled
        && device.limits().max_storage_buffer_binding_size
            <= wgpu::Limits::default().max_storage_buffer_binding_size
}

pub(crate) fn fit_decoded_maps(
    scene: &Scene,
    device: &wgpu::Device,
    materials: &[SglMaterial],
    images: &mut [SglImage],
) -> Result<(), String> {
    if !baseline_ray_storage(scene, device) {
        return Ok(());
    }
    for (index, map) in images.iter_mut().enumerate() {
        let SglImage::Rgba8(image) = map else {
            continue;
        };
        if image.width().max(image.height()) <= 512 {
            continue;
        }
        let references =
            |texture: Option<MaterialTexture>| texture.is_some_and(|t| t.image == index);
        if materials
            .iter()
            .any(|m| m.alpha != AlphaMode::Opaque && references(m.base_texture))
        {
            continue;
        }
        let srgb = materials.iter().any(|m| {
            [
                m.base_texture,
                m.emissive_texture,
                m.specular_color_texture,
                m.sheen_color_texture,
                m.diffuse_transmission_color_texture,
            ]
            .into_iter()
            .any(references)
        });
        let chain = sgl_3d::asset::Rgba8MipChain::new(std::mem::take(image))
            .map_err(|err| format!("texture {index}: {err}"))?;
        *image = chain
            .levels(srgb)
            .iter()
            .find(|level| level.width().max(level.height()) <= 512)
            .expect("complete mip chain")
            .clone();
    }
    Ok(())
}

const FALLBACK_TEXTURE_SIZE: u32 = 32;

/// Fallback synthesis policy when a material kit or any referenced texture map is missing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProceduralFallbackKind {
    #[default]
    Checkerboard,
    FlatPbr,
    None,
}

/// Projection mode for [`MicroDetailDef`] (mirrors `sgl_3d::DetailProjection`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailProjectionDef {
    #[default]
    Uv,
    Triplanar,
}

/// Optional micro-detail normal configuration in `.mat.ron` (mirrors `sgl_3d::MicroDetail`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MicroDetailDef {
    #[serde(default)]
    pub projection: DetailProjectionDef,
    pub scale: f32,
    pub strength: f32,
    pub fade_start: f32,
    pub fade_end: f32,
}

/// Optional physical wetness configuration in `.mat.ron` (mirrors `sgl_3d::Wetness`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WetnessDef {
    pub level: f32,
    pub porosity: f32,
}

/// Authored PBR material kit descriptor loaded from `assets/materials/*.mat.ron` or registered
/// programmatically (`PG-1`, `REN-4`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "RawPbrMaterialDef")]
pub struct PbrMaterialDef {
    pub name: String,
    pub albedo_texture: Option<String>,
    pub normal_texture: Option<String>,
    /// Packed ORM map: `R = Ambient Occlusion`, `G = Roughness`, `B = Metallic`.
    pub orm_texture: Option<String>,
    pub emissive_texture: Option<String>,
    /// Optional repeating linear normal map used by [`Self::micro_detail`].
    pub detail_normal_texture: Option<String>,
    pub micro_detail: Option<MicroDetailDef>,
    pub wetness: Option<WetnessDef>,
    pub base_color: [f32; 4],
    pub roughness_factor: f32,
    pub metallic_factor: f32,
    pub occlusion_strength: f32,
    pub normal_scale: f32,
    pub emissive_color: [f32; 3],
    pub emissive_strength: f32,
    pub uv_scale: [f32; 2],
    pub uv_offset: [f32; 2],
    pub uv_rotation: f32,
    pub double_sided: bool,
    pub alpha_masked: bool,
    pub alpha_cutoff: f32,
    pub ray_alpha_cutoff: Option<f32>,
    pub emits_into_gi: bool,
    pub flip_normal_green: bool,
    pub procedural_fallback: ProceduralFallbackKind,
}

impl Default for PbrMaterialDef {
    fn default() -> Self {
        Self {
            name: String::new(),
            albedo_texture: None,
            normal_texture: None,
            orm_texture: None,
            emissive_texture: None,
            detail_normal_texture: None,
            micro_detail: None,
            wetness: None,
            base_color: [1.0, 1.0, 1.0, 1.0],
            roughness_factor: 0.8,
            metallic_factor: 0.0,
            occlusion_strength: 1.0,
            normal_scale: 1.0,
            emissive_color: [0.0, 0.0, 0.0],
            emissive_strength: 1.0,
            uv_scale: [1.0, 1.0],
            uv_offset: [0.0, 0.0],
            uv_rotation: 0.0,
            double_sided: false,
            alpha_masked: false,
            alpha_cutoff: 0.5,
            ray_alpha_cutoff: None,
            emits_into_gi: true,
            flip_normal_green: false,
            procedural_fallback: ProceduralFallbackKind::Checkerboard,
        }
    }
}

/// Helper for `.mat.ron` deserialization so omitted `roughness_factor` / `metallic_factor`
/// default to `1.0` when `orm_texture.is_some()` and `0.8` / `0.0` otherwise.
#[derive(Deserialize)]
#[serde(default)]
struct RawPbrMaterialDef {
    name: String,
    albedo_texture: Option<String>,
    normal_texture: Option<String>,
    orm_texture: Option<String>,
    emissive_texture: Option<String>,
    detail_normal_texture: Option<String>,
    micro_detail: Option<MicroDetailDef>,
    wetness: Option<WetnessDef>,
    base_color: [f32; 4],
    #[serde(default, deserialize_with = "deserialize_some_f32")]
    roughness_factor: Option<f32>,
    #[serde(default, deserialize_with = "deserialize_some_f32")]
    metallic_factor: Option<f32>,
    occlusion_strength: f32,
    normal_scale: f32,
    emissive_color: [f32; 3],
    emissive_strength: f32,
    uv_scale: [f32; 2],
    uv_offset: [f32; 2],
    uv_rotation: f32,
    double_sided: bool,
    alpha_masked: bool,
    alpha_cutoff: f32,
    ray_alpha_cutoff: Option<f32>,
    emits_into_gi: bool,
    flip_normal_green: bool,
    procedural_fallback: ProceduralFallbackKind,
}

fn deserialize_some_f32<'de, D>(deserializer: D) -> Result<Option<f32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    f32::deserialize(deserializer).map(Some)
}

impl Default for RawPbrMaterialDef {
    fn default() -> Self {
        let d = PbrMaterialDef::default();
        Self {
            name: d.name,
            albedo_texture: d.albedo_texture,
            normal_texture: d.normal_texture,
            orm_texture: d.orm_texture,
            emissive_texture: d.emissive_texture,
            detail_normal_texture: d.detail_normal_texture,
            micro_detail: d.micro_detail,
            wetness: d.wetness,
            base_color: d.base_color,
            roughness_factor: None,
            metallic_factor: None,
            occlusion_strength: d.occlusion_strength,
            normal_scale: d.normal_scale,
            emissive_color: d.emissive_color,
            emissive_strength: d.emissive_strength,
            uv_scale: d.uv_scale,
            uv_offset: d.uv_offset,
            uv_rotation: d.uv_rotation,
            double_sided: d.double_sided,
            alpha_masked: d.alpha_masked,
            alpha_cutoff: d.alpha_cutoff,
            ray_alpha_cutoff: d.ray_alpha_cutoff,
            emits_into_gi: d.emits_into_gi,
            flip_normal_green: d.flip_normal_green,
            procedural_fallback: d.procedural_fallback,
        }
    }
}

impl From<RawPbrMaterialDef> for PbrMaterialDef {
    fn from(raw: RawPbrMaterialDef) -> Self {
        let has_orm = raw.orm_texture.is_some();
        Self {
            name: raw.name,
            albedo_texture: raw.albedo_texture,
            normal_texture: raw.normal_texture,
            orm_texture: raw.orm_texture,
            emissive_texture: raw.emissive_texture,
            detail_normal_texture: raw.detail_normal_texture,
            micro_detail: raw.micro_detail,
            wetness: raw.wetness,
            base_color: raw.base_color,
            roughness_factor: raw
                .roughness_factor
                .unwrap_or(if has_orm { 1.0 } else { 0.8 }),
            metallic_factor: raw
                .metallic_factor
                .unwrap_or(if has_orm { 1.0 } else { 0.0 }),
            occlusion_strength: raw.occlusion_strength,
            normal_scale: raw.normal_scale,
            emissive_color: raw.emissive_color,
            emissive_strength: raw.emissive_strength,
            uv_scale: raw.uv_scale,
            uv_offset: raw.uv_offset,
            uv_rotation: raw.uv_rotation,
            double_sided: raw.double_sided,
            alpha_masked: raw.alpha_masked,
            alpha_cutoff: raw.alpha_cutoff,
            ray_alpha_cutoff: raw.ray_alpha_cutoff,
            emits_into_gi: raw.emits_into_gi,
            flip_normal_green: raw.flip_normal_green,
            procedural_fallback: raw.procedural_fallback,
        }
    }
}

impl PbrMaterialDef {
    /// Parse a `.mat.ron` descriptor, applying ORM-aware defaults (`1.0` when `orm_texture` is set).
    pub fn from_ron_str(text: &str) -> Result<Self, String> {
        ron::from_str::<Self>(text).map_err(|e| format!("parsing .mat.ron: {e}"))
    }
}

/// Cache key combining a kit's `AssetId` with effective per-submesh material overrides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MaterialVariantKey {
    pub material_key: AssetId,
    pub uv_scale_bits: [u32; 2],
    pub roughness_bits: u32,
    pub metallic_bits: u32,
    pub emissive_bits: [u32; 3],
    pub alpha_cutoff_bits: u32,
    pub flags: u8,
}

const INHERIT_KIT_FACTOR_SENTINEL: u32 = u32::MAX;

#[inline]
fn explicit_submesh_roughness(mesh: &ChunkVisualMesh) -> Option<f32> {
    let r = sanitize_finite(mesh.roughness, 0.85).clamp(0.0, 1.0);
    if mesh.material_key.is_none() || (r - 0.85).abs() > 1e-5 {
        Some(r)
    } else {
        None
    }
}

#[inline]
fn explicit_submesh_metallic(mesh: &ChunkVisualMesh) -> Option<f32> {
    let m = sanitize_finite(mesh.metallic, 0.0).clamp(0.0, 1.0);
    if mesh.material_key.is_none() || m.abs() > 1e-5 {
        Some(m)
    } else {
        None
    }
}

impl MaterialVariantKey {
    fn from_chunk_mesh(mesh: &ChunkVisualMesh) -> Self {
        let uv_scale = [
            sanitize_nonzero_finite(mesh.uv_scale[0], 1.0),
            sanitize_nonzero_finite(mesh.uv_scale[1], 1.0),
        ];
        let roughness_bits =
            explicit_submesh_roughness(mesh).map_or(INHERIT_KIT_FACTOR_SENTINEL, canon_f32_bits);
        let metallic_bits =
            explicit_submesh_metallic(mesh).map_or(INHERIT_KIT_FACTOR_SENTINEL, canon_f32_bits);
        let emissive = [
            sanitize_finite(mesh.emissive[0], 0.0).max(0.0),
            sanitize_finite(mesh.emissive[1], 0.0).max(0.0),
            sanitize_finite(mesh.emissive[2], 0.0).max(0.0),
        ];
        let alpha_cutoff = sanitize_finite(mesh.alpha_cutoff, 0.5).clamp(0.001, 1.0);
        let flags = u8::from(mesh.double_sided)
            | (u8::from(mesh.alpha_masked) << 1)
            | (u8::from(mesh.emits_into_gi) << 2);
        Self {
            material_key: mesh.material_key,
            uv_scale_bits: [canon_f32_bits(uv_scale[0]), canon_f32_bits(uv_scale[1])],
            roughness_bits,
            metallic_bits,
            emissive_bits: [
                canon_f32_bits(emissive[0]),
                canon_f32_bits(emissive[1]),
                canon_f32_bits(emissive[2]),
            ],
            alpha_cutoff_bits: canon_f32_bits(alpha_cutoff),
            flags,
        }
    }
}

/// Summary metadata retained per resolved `MaterialId` for diagnostics and testing.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedMaterialInfo {
    pub material_key: AssetId,
    pub has_albedo: bool,
    pub has_normal: bool,
    pub has_orm: bool,
    pub has_emissive: bool,
    pub packed_occlusion: bool,
    pub normal_green_flipped: bool,
    pub used_procedural_fallback: bool,
    pub uv_transform: UvTransform,
    pub double_sided: bool,
    pub alpha_masked: bool,
    pub alpha_cutoff: f32,
    pub emits_into_gi: bool,
}

/// Registry resolving `ChunkVisualMesh::material_key` + per-submesh overrides into cached
/// `sgl_3d::MaterialId`s with `.mat.ron` loading, ORM single-sample packing, DirectX normal
/// correction, deterministic procedural fallbacks, and live hot-reload eviction (`PG-1`, `REN-4`).
#[derive(Default)]
pub struct PbrMaterialRegistry {
    defs: FxHashMap<AssetId, PbrMaterialDef>,
    variants: FxHashMap<MaterialVariantKey, MaterialId>,
    info_by_id: FxHashMap<MaterialId, ResolvedMaterialInfo>,
    path_dependencies: FxHashMap<String, Vec<MaterialVariantKey>>,
    asset_dependencies: FxHashMap<AssetId, Vec<MaterialVariantKey>>,
    retired_materials: Vec<MaterialId>,
    // Caustics and ray emission retain receivers independently of model meshes.
    pub(crate) emission_receivers: Vec<MaterialId>,
    pub(crate) caustics_receiver: Option<MaterialId>,
    pinned_material_keys: FxHashSet<AssetId>,
    diagnostics: Vec<String>,
}

impl PbrMaterialRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn receivers_into(
        &self,
        asset: AssetId,
        eligible: impl Fn(MaterialId) -> bool,
        out: &mut Vec<MaterialId>,
    ) {
        out.clear();
        if asset.is_none() {
            return;
        }
        for (key, &id) in &self.variants {
            if key.material_key == asset && eligible(id) {
                out.push(id);
            }
        }
        if out.len() > 1 {
            out.sort_unstable_by_key(|&id| {
                self.variants
                    .iter()
                    .find_map(|(key, &mid)| {
                        (mid == id).then_some((
                            key.uv_scale_bits,
                            key.roughness_bits,
                            key.metallic_bits,
                            key.emissive_bits,
                            key.alpha_cutoff_bits,
                            key.flags,
                        ))
                    })
            });
        }
    }

    pub(crate) fn receiver(
        &self,
        asset: AssetId,
        eligible: impl Fn(MaterialId) -> bool,
    ) -> Option<MaterialId> {
        if asset.is_none() {
            return None;
        }
        self.variants
            .iter()
            .filter(|(key, id)| key.material_key == asset && eligible(**id))
            .min_by_key(|(key, _)| {
                (
                    key.uv_scale_bits,
                    key.roughness_bits,
                    key.metallic_bits,
                    key.emissive_bits,
                    key.alpha_cutoff_bits,
                    key.flags,
                )
            })
            .map(|(_, &id)| id)
    }

    /// Programmatically register a [`PbrMaterialDef`] for `material_key`, retiring any cached
    /// variants for that key so subsequent resolves build fresh GPU materials.
    pub fn register_def(&mut self, material_key: AssetId, def: PbrMaterialDef) {
        self.defs.insert(material_key, def);
        self.invalidate_material_key(material_key);
    }

    /// Return accumulated material warnings/diagnostics.
    #[must_use]
    pub fn diagnostics(&self) -> &[String] {
        &self.diagnostics
    }

    /// Clear accumulated diagnostics.
    pub fn clear_diagnostics(&mut self) {
        self.diagnostics.clear();
    }

    /// Number of currently cached `MaterialVariantKey -> MaterialId` entries.
    #[must_use]
    pub fn variant_count(&self) -> usize {
        self.variants.len()
    }

    /// Number of retired `MaterialId`s waiting to be removed from `sgl_3d::Scene`.
    #[must_use]
    pub fn retired_count(&self) -> usize {
        self.retired_materials.len()
    }

    /// Inspect metadata recorded when `id` was uploaded to `sgl_3d::Scene`.
    #[must_use]
    pub fn material_info(&self, id: MaterialId) -> Option<&ResolvedMaterialInfo> {
        self.info_by_id.get(&id)
    }

    /// Pin `material_keys` declared by active [`mycelium_api::PreloadAsset3d`] entities so chunk
    /// eviction during level transitions does not discard preloaded materials before their chunks arrive.
    pub fn set_pinned_materials(&mut self, keys: impl IntoIterator<Item = AssetId>) {
        self.pinned_material_keys.clear();
        for key in keys {
            if !key.is_none() {
                self.pinned_material_keys.insert(key);
            }
        }
    }

    /// Preload the default opaque chunk variant for `material_key` so its `.mat.ron` and textures
    /// are decoded and uploaded before chunk streaming arrives (`REN-8`, `ARCH-4`).
    pub fn preload_material(
        &mut self,
        assets: &mut AssetSource,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        material_key: AssetId,
        default_terrain_material: MaterialId,
    ) -> Result<MaterialId, String> {
        if material_key.is_none() {
            return Ok(default_terrain_material);
        }
        let dummy = ChunkVisualMesh {
            material_key,
            ..ChunkVisualMesh::default()
        };
        self.resolve_for_chunk_mesh(
            assets,
            scene,
            device,
            queue,
            &dummy,
            default_terrain_material,
        )
    }

    /// Resolve (or upload and cache) the `sgl_3d::MaterialId` for one [`ChunkVisualMesh`] submesh.
    pub fn resolve_for_chunk_mesh(
        &mut self,
        assets: &mut AssetSource,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        mesh: &ChunkVisualMesh,
        default_terrain_material: MaterialId,
    ) -> Result<MaterialId, String> {
        if mesh.material_key.is_none() && matches_default_terrain_material(mesh) {
            return Ok(default_terrain_material);
        }

        let variant_key = MaterialVariantKey::from_chunk_mesh(mesh);
        if let Some(&cached) = self.variants.get(&variant_key) {
            return Ok(cached);
        }

        if mesh.material_key.is_none() {
            return self.create_untextured_variant(scene, device, queue, mesh, variant_key);
        }

        let (def, mut dep_paths, mut dep_ids, mut used_fallback) =
            self.discover_material_def(assets, mesh.material_key);
        dep_ids.push(mesh.material_key);

        let uv_transform = UvTransform {
            offset: [
                sanitize_finite(def.uv_offset[0], 0.0),
                sanitize_finite(def.uv_offset[1], 0.0),
            ],
            rotation: sanitize_finite(def.uv_rotation, 0.0),
            scale: [
                sanitize_nonzero_finite(def.uv_scale[0] * mesh.uv_scale[0], 1.0),
                sanitize_nonzero_finite(def.uv_scale[1] * mesh.uv_scale[1], 1.0),
            ],
        };

        let mut images: Vec<SglImage> = Vec::new();
        let mut base_texture: Option<MaterialTexture> = None;
        let mut normal_texture: Option<MaterialTexture> = None;
        let mut mr_texture: Option<MaterialTexture> = None;
        let mut occlusion_texture: Option<MaterialTexture> = None;
        let mut emissive_texture: Option<MaterialTexture> = None;
        let mut detail_image: Option<usize> = None;
        let mut normal_green_flipped = false;

        let make_tex = |idx: usize| MaterialTexture {
            image: idx,
            sampler: Sampler::default(),
            uv_set: UvSet::Uv0,
            transform: uv_transform,
        };

        let mut missing_albedo = false;
        let mut missing_normal = false;
        let mut missing_orm = false;

        if let Some(ref rel) = def.albedo_texture {
            let norm = normalize_asset_path(rel).into_owned();
            let id = assets.register_path(&norm);
            dep_paths.push(norm.clone());
            dep_ids.push(id);
            match assets.load_sgl3d_image_with_origin(id) {
                Ok((img, _, _)) => {
                    let idx = images.len();
                    images.push(img);
                    base_texture = Some(make_tex(idx));
                }
                Err(err) => {
                    missing_albedo = true;
                    self.push_diagnostic(format!(
                        "material `{}` missing albedo texture `{norm}`: {err}",
                        kit_label(&def, mesh.material_key)
                    ));
                }
            }
        }

        if let Some(ref rel) = def.normal_texture {
            let norm = normalize_asset_path(rel).into_owned();
            let id = assets.register_path(&norm);
            dep_paths.push(norm.clone());
            dep_ids.push(id);
            match assets.load_sgl3d_image_with_origin(id) {
                Ok((mut img, origin, is_ktx2)) => {
                    if validate_and_fix_normal_map(
                        &mut img,
                        &norm,
                        origin,
                        is_ktx2,
                        def.flip_normal_green,
                        &mut self.diagnostics,
                    ) {
                        normal_green_flipped = true;
                    }
                    let idx = images.len();
                    images.push(img);
                    normal_texture = Some(make_tex(idx));
                }
                Err(err) => {
                    missing_normal = true;
                    self.push_diagnostic(format!(
                        "material `{}` missing normal texture `{norm}`: {err}",
                        kit_label(&def, mesh.material_key)
                    ));
                }
            }
        }

        if let Some(ref rel) = def.orm_texture {
            let norm = normalize_asset_path(rel).into_owned();
            let id = assets.register_path(&norm);
            dep_paths.push(norm.clone());
            dep_ids.push(id);
            match assets.load_sgl3d_image_with_origin(id) {
                Ok((img, _, _)) => {
                    let idx = images.len();
                    images.push(img);
                    let orm_tex = make_tex(idx);
                    mr_texture = Some(orm_tex);
                    occlusion_texture = Some(orm_tex);
                }
                Err(err) => {
                    missing_orm = true;
                    self.push_diagnostic(format!(
                        "material `{}` missing ORM texture `{norm}`: {err}",
                        kit_label(&def, mesh.material_key)
                    ));
                }
            }
        }

        if let Some(ref rel) = def.emissive_texture {
            let norm = normalize_asset_path(rel).into_owned();
            let id = assets.register_path(&norm);
            dep_paths.push(norm.clone());
            dep_ids.push(id);
            match assets.load_sgl3d_image_with_origin(id) {
                Ok((img, _, _)) => {
                    let idx = images.len();
                    images.push(img);
                    emissive_texture = Some(make_tex(idx));
                }
                Err(err) => {
                    self.push_diagnostic(format!(
                        "material `{}` missing emissive texture `{norm}`: {err}",
                        kit_label(&def, mesh.material_key)
                    ));
                }
            }
        }

        if let Some(ref rel) = def.detail_normal_texture {
            let norm = normalize_asset_path(rel).into_owned();
            let id = assets.register_path(&norm);
            dep_paths.push(norm.clone());
            dep_ids.push(id);
            match assets.load_sgl3d_image_with_origin(id) {
                Ok((mut img, origin, is_ktx2)) => {
                    validate_and_fix_normal_map(
                        &mut img,
                        &norm,
                        origin,
                        is_ktx2,
                        def.flip_normal_green,
                        &mut self.diagnostics,
                    );
                    let idx = images.len();
                    images.push(img);
                    detail_image = Some(idx);
                }
                Err(err) => {
                    self.push_diagnostic(format!(
                        "material `{}` missing detail normal texture `{norm}`: {err}",
                        kit_label(&def, mesh.material_key)
                    ));
                }
            }
        }

        let effective_rough = explicit_submesh_roughness(mesh)
            .unwrap_or_else(|| sanitize_finite(def.roughness_factor, 0.8).clamp(0.0, 1.0));
        let effective_metal = explicit_submesh_metallic(mesh)
            .unwrap_or_else(|| sanitize_finite(def.metallic_factor, 0.0).clamp(0.0, 1.0));

        // Synthesize deterministic 32x32 procedural fallback maps when a kit or referenced map is absent.
        let mut synthesized_orm = false;
        if def.procedural_fallback != ProceduralFallbackKind::None {
            let need_full_fallback = used_fallback;
            if (need_full_fallback || missing_albedo) && base_texture.is_none() {
                let img = synthesize_fallback_albedo(
                    mesh.material_key,
                    def.base_color,
                    def.procedural_fallback,
                );
                let idx = images.len();
                images.push(SglImage::Rgba8(img));
                base_texture = Some(make_tex(idx));
                used_fallback = true;
            }
            if (need_full_fallback || missing_normal) && normal_texture.is_none() {
                let img = synthesize_fallback_normal();
                let idx = images.len();
                images.push(SglImage::Rgba8(img));
                normal_texture = Some(make_tex(idx));
                used_fallback = true;
            }
            if (need_full_fallback || missing_orm) && mr_texture.is_none() {
                let img = synthesize_fallback_orm(effective_rough, effective_metal);
                let idx = images.len();
                images.push(SglImage::Rgba8(img));
                let orm_tex = make_tex(idx);
                mr_texture = Some(orm_tex);
                occlusion_texture = Some(orm_tex);
                used_fallback = true;
                synthesized_orm = true;
            }
        }

        let double_sided = def.double_sided || mesh.double_sided;
        let alpha_masked = def.alpha_masked || mesh.alpha_masked;
        let cutoff = effective_alpha_cutoff(&def, mesh);
        let alpha = if alpha_masked {
            AlphaMode::Mask { cutoff }
        } else {
            AlphaMode::Opaque
        };
        let emits_into_gi = def.emits_into_gi && mesh.emits_into_gi;
        let emissive_strength = sanitize_finite(def.emissive_strength, 1.0).max(0.0);
        let emissive = [
            sanitize_finite(def.emissive_color[0], 0.0).max(0.0) * emissive_strength
                + sanitize_finite(mesh.emissive[0], 0.0).max(0.0),
            sanitize_finite(def.emissive_color[1], 0.0).max(0.0) * emissive_strength
                + sanitize_finite(mesh.emissive[1], 0.0).max(0.0),
            sanitize_finite(def.emissive_color[2], 0.0).max(0.0) * emissive_strength
                + sanitize_finite(mesh.emissive[2], 0.0).max(0.0),
        ];

        let base = [
            sanitize_finite(def.base_color[0], 1.0).max(0.0),
            sanitize_finite(def.base_color[1], 1.0).max(0.0),
            sanitize_finite(def.base_color[2], 1.0).max(0.0),
            sanitize_finite(def.base_color[3], 1.0).clamp(0.0, 1.0),
        ];
        // When procedural ORM encodes effective roughness/metallic directly into its G/B channels,
        // keep material multipliers at `1.0` so we don't square them; never force metallic to 1.0
        // when no ORM texture was synthesized.
        let (roughness, metallic) = if synthesized_orm {
            (1.0, 1.0)
        } else {
            (effective_rough, effective_metal)
        };

        let micro_detail = def.micro_detail.filter(|_| detail_image.is_some()).map(|d| {
            let fade_start = sanitize_finite(d.fade_start, 8.0).max(0.0);
            let fade_end = sanitize_finite(d.fade_end, 18.0).max(fade_start + 1e-3);
            MicroDetail {
                projection: match d.projection {
                    DetailProjectionDef::Uv => DetailProjection::Uv,
                    DetailProjectionDef::Triplanar => DetailProjection::Triplanar,
                },
                scale: sanitize_nonzero_finite(d.scale, 4.0).abs(),
                strength: sanitize_finite(d.strength, 0.5).max(0.0),
                fade_start,
                fade_end,
            }
        });
        let wetness = def.wetness.map(|w| Wetness {
            level: sanitize_finite(w.level, 0.0).clamp(0.0, 1.0),
            porosity: sanitize_finite(w.porosity, 0.0).clamp(0.0, 1.0),
        });
        let ray_alpha_cutoff = def
            .ray_alpha_cutoff
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.0));

        let sgl_mat = SglMaterial {
            name: kit_label(&def, mesh.material_key),
            base,
            emissive,
            metallic,
            roughness,
            base_texture,
            mr_texture,
            occlusion_texture,
            occlusion_strength: sanitize_finite(def.occlusion_strength, 1.0).clamp(0.0, 1.0),
            emissive_texture,
            normal_texture,
            normal_scale: sanitize_finite(def.normal_scale, 1.0),
            detail_image,
            micro_detail,
            wetness,
            double_sided,
            emits_into_gi,
            alpha,
            ..Default::default()
        };

        let materials = [sgl_mat];
        fit_decoded_maps(scene, device, &materials, &mut images)?;
        let ids = scene
            .add_materials(device, queue, &materials, &images)
            .map_err(|err| {
                format!(
                    "failed to upload PBR material kit `{}`: {err}",
                    kit_label(&def, mesh.material_key)
                )
            })?;
        let mat_id = ids[0];
        if let Some(cutoff) = ray_alpha_cutoff
            && let Ok(mut surf) = scene.material(mat_id)
        {
            surf.ray_alpha_cutoff = Some(cutoff);
            let _ = scene.set_material(queue, mat_id, surf);
        }

        self.variants.insert(variant_key, mat_id);
        self.info_by_id.insert(
            mat_id,
            ResolvedMaterialInfo {
                material_key: mesh.material_key,
                has_albedo: base_texture.is_some(),
                has_normal: normal_texture.is_some(),
                has_orm: mr_texture.is_some(),
                has_emissive: emissive_texture.is_some(),
                packed_occlusion: occlusion_texture.is_some() && occlusion_texture == mr_texture,
                normal_green_flipped,
                used_procedural_fallback: used_fallback,
                uv_transform,
                double_sided,
                alpha_masked,
                alpha_cutoff: cutoff,
                emits_into_gi,
            },
        );
        self.record_dependencies(variant_key, dep_paths, dep_ids);
        Ok(mat_id)
    }

    /// Evict cached material variants depending on `rel_path` (a `.mat.ron` kit or referenced
    /// texture map), queuing old `MaterialId`s into `retired_materials` and returning the
    /// invalidated `ChunkVisualMesh::material_key` set.
    pub fn invalidate_path(&mut self, rel_path: &str) -> FxHashSet<AssetId> {
        let mut invalidated = FxHashSet::default();
        let norm = normalize_asset_path(rel_path);
        if norm.is_empty() {
            return invalidated;
        }
        let norm_str = norm.as_ref();
        self.evict_variants_for_path(norm_str, &mut invalidated);
        let id = AssetId::from_path(norm_str);
        self.evict_variants_for_asset_id(id, &mut invalidated);
        if let Some(stripped) = norm_str.strip_prefix("assets/") {
            self.evict_variants_for_path(stripped, &mut invalidated);
            self.evict_variants_for_asset_id(AssetId::from_path(stripped), &mut invalidated);
        } else {
            let prefixed = format!("assets/{norm_str}");
            self.evict_variants_for_path(&prefixed, &mut invalidated);
            self.evict_variants_for_asset_id(AssetId::from_path(&prefixed), &mut invalidated);
        }
        invalidated
    }

    /// Evict cached material variants affected by `dirty_ids` from `AssetSource`, appending
    /// invalidated `material_key`s into `out_keys`. Allocates zero heap memory when `dirty_ids`
    /// hits no tracked dependencies (`ARCH-4`).
    pub fn invalidate_dirty_assets(
        &mut self,
        assets: &AssetSource,
        dirty_ids: &[AssetId],
        out_keys: &mut FxHashSet<AssetId>,
    ) {
        for &id in dirty_ids {
            self.evict_variants_for_asset_id(id, out_keys);
            if let Some(path) = assets.resolve_path(id) {
                let norm = normalize_asset_path(path);
                if self.path_dependencies.contains_key(norm.as_ref()) {
                    let owned = norm.into_owned();
                    self.evict_variants_for_path(&owned, out_keys);
                }
            }
        }
    }

    /// Free retired `MaterialId`s no longer referenced by any `sgl_3d` model mesh or protected by
    /// `is_protected` (e.g. still referenced by in-flight worker jobs or pending chunk uploads).
    pub fn collect_retired_if<F>(&mut self, scene: &mut Scene, mut is_protected: F) -> usize
    where
        F: FnMut(MaterialId) -> bool,
    {
        if self.retired_materials.is_empty() {
            return 0;
        }
        let mut freed = 0usize;
        let mut idx = 0usize;
        while idx < self.retired_materials.len() {
            let id = self.retired_materials[idx];
            if self.caustics_receiver == Some(id)
                || self.emission_receivers.contains(&id)
                || is_protected(id)
            {
                idx += 1;
                continue;
            }
            if scene.remove_material(id).is_ok() {
                self.info_by_id.remove(&id);
                self.retired_materials.swap_remove(idx);
                freed += 1;
            } else {
                idx += 1;
            }
        }
        freed
    }

    /// On a streaming eviction, discard unused variants before the next
    /// level competes for the same GPU storage. Scene rejects removals
    /// referenced by a resident model, jobs protect their own inputs.
    pub fn release_unused(
        &mut self,
        scene: &mut Scene,
        chunks: &crate::chunk_gpu::ChunkSceneTable,
    ) {
        self.release_unused_with(scene, chunks, |_, _| {});
    }

    pub(crate) fn release_unused_with(
        &mut self,
        scene: &mut Scene,
        chunks: &crate::chunk_gpu::ChunkSceneTable,
        mut on_detach_emission: impl FnMut(&mut Scene, MaterialId),
    ) {
        let protected = |id| chunks.is_material_pending_or_in_flight(id);
        self.collect_retired_if(scene, protected);
        self.variants.retain(|key, &mut id| {
            if self.caustics_receiver == Some(id)
                || self.pinned_material_keys.contains(&key.material_key)
                || protected(id)
            {
                return true;
            }
            if scene.remove_material(id).is_ok() {
                on_detach_emission(scene, id);
                self.emission_receivers.retain(|&m| m != id);
                self.info_by_id.remove(&id);
                return false;
            }
            true
        });
        self.path_dependencies.retain(|_, keys| {
            keys.retain(|key| self.variants.contains_key(key));
            !keys.is_empty()
        });
        self.asset_dependencies.retain(|_, keys| {
            keys.retain(|key| self.variants.contains_key(key));
            !keys.is_empty()
        });
    }

    /// Free retired `MaterialId`s no longer referenced by any `sgl_3d` model mesh.
    pub fn collect_retired(&mut self, scene: &mut Scene) -> usize {
        self.collect_retired_if(scene, |_| false)
    }

    fn invalidate_material_key(&mut self, material_key: AssetId) {
        let mut dummy = FxHashSet::default();
        self.evict_variants_for_asset_id(material_key, &mut dummy);
    }

    fn evict_variants_for_path(&mut self, path: &str, out_keys: &mut FxHashSet<AssetId>) {
        if let Some(keys) = self.path_dependencies.remove(path) {
            for vk in keys {
                if let Some(mat_id) = self.variants.remove(&vk) {
                    self.retired_materials.push(mat_id);
                    out_keys.insert(vk.material_key);
                }
            }
        }
    }

    fn evict_variants_for_asset_id(&mut self, id: AssetId, out_keys: &mut FxHashSet<AssetId>) {
        if let Some(keys) = self.asset_dependencies.remove(&id) {
            for vk in keys {
                if let Some(mat_id) = self.variants.remove(&vk) {
                    self.retired_materials.push(mat_id);
                    out_keys.insert(vk.material_key);
                }
            }
        }
    }

    fn record_dependencies(
        &mut self,
        variant_key: MaterialVariantKey,
        dep_paths: Vec<String>,
        dep_ids: Vec<AssetId>,
    ) {
        for path in dep_paths {
            let list = self.path_dependencies.entry(path).or_default();
            if !list.contains(&variant_key) {
                list.push(variant_key);
            }
        }
        for id in dep_ids {
            if id.is_none() {
                continue;
            }
            let list = self.asset_dependencies.entry(id).or_default();
            if !list.contains(&variant_key) {
                list.push(variant_key);
            }
        }
    }

    fn create_untextured_variant(
        &mut self,
        scene: &mut Scene,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        mesh: &ChunkVisualMesh,
        variant_key: MaterialVariantKey,
    ) -> Result<MaterialId, String> {
        let cutoff = sanitize_finite(mesh.alpha_cutoff, 0.5).clamp(0.001, 1.0);
        let alpha = if mesh.alpha_masked {
            AlphaMode::Mask { cutoff }
        } else {
            AlphaMode::Opaque
        };
        let sgl_mat = SglMaterial {
            name: "mycelium-chunk-untextured".into(),
            base: [1.0, 1.0, 1.0, 1.0],
            emissive: [
                sanitize_finite(mesh.emissive[0], 0.0).max(0.0),
                sanitize_finite(mesh.emissive[1], 0.0).max(0.0),
                sanitize_finite(mesh.emissive[2], 0.0).max(0.0),
            ],
            metallic: sanitize_finite(mesh.metallic, 0.0).clamp(0.0, 1.0),
            roughness: sanitize_finite(mesh.roughness, 0.85).clamp(0.0, 1.0),
            double_sided: mesh.double_sided,
            emits_into_gi: mesh.emits_into_gi,
            alpha,
            ..Default::default()
        };
        let ids = scene
            .add_materials(device, queue, &[sgl_mat], &[])
            .map_err(|err| format!("failed to register untextured chunk material: {err}"))?;
        let mat_id = ids[0];
        self.variants.insert(variant_key, mat_id);
        self.info_by_id.insert(
            mat_id,
            ResolvedMaterialInfo {
                material_key: AssetId::NONE,
                has_albedo: false,
                has_normal: false,
                has_orm: false,
                has_emissive: false,
                packed_occlusion: false,
                normal_green_flipped: false,
                used_procedural_fallback: false,
                uv_transform: UvTransform::IDENTITY,
                double_sided: mesh.double_sided,
                alpha_masked: mesh.alpha_masked,
                alpha_cutoff: cutoff,
                emits_into_gi: mesh.emits_into_gi,
            },
        );
        Ok(mat_id)
    }

    fn discover_material_def(
        &mut self,
        assets: &mut AssetSource,
        material_key: AssetId,
    ) -> (PbrMaterialDef, Vec<String>, Vec<AssetId>, bool) {
        // 1. Explicitly registered programmatic definition.
        if let Some(def) = self.defs.get(&material_key) {
            return (def.clone(), Vec::new(), Vec::new(), false);
        }

        // 2. Resolved path from `AssetSource` (`.mat.ron` or texture stem).
        if let Some(resolved) = assets.resolve_path(material_key).map(str::to_owned) {
            let norm = normalize_asset_path(&resolved).into_owned();
            if ends_with_ignore_ascii_case(&norm, ".mat.ron") {
                let path_id = assets.register_path(&norm);
                match assets.load_utf8(path_id) {
                    Ok(text) => match PbrMaterialDef::from_ron_str(&text) {
                        Ok(mut def) => {
                            if def.name.is_empty() {
                                def.name = norm.clone();
                            }
                            return (def, vec![norm], vec![path_id], false);
                        }
                        Err(err) => {
                            self.push_diagnostic(format!(
                                "failed to parse material kit `{norm}`: {err}; using procedural fallback"
                            ));
                            return (
                                PbrMaterialDef {
                                    name: norm.clone(),
                                    ..Default::default()
                                },
                                vec![norm],
                                vec![path_id],
                                true,
                            );
                        }
                    },
                    Err(err) => {
                        self.push_diagnostic(format!(
                            "failed to load material kit `{norm}`: {err}; using procedural fallback"
                        ));
                        return (
                            PbrMaterialDef {
                                name: norm.clone(),
                                ..Default::default()
                            },
                            vec![norm],
                            vec![path_id],
                            true,
                        );
                    }
                }
            }

            // Stem or texture-file probing: `<stem>_{albedo,basecolor,normal,nrm,orm,arm,emissive}.{ktx2,png,jpg,jpeg}`.
            let stem = extract_texture_kit_stem(&norm);
            let mut albedo = probe_map(assets, &stem, &["albedo", "basecolor"]);
            let normal = probe_map(assets, &stem, &["normal", "nrm"]);
            let orm = probe_map(assets, &stem, &["orm", "arm"]);
            let emissive = probe_map(assets, &stem, &["emissive"]);
            if albedo.is_none()
                && normal.is_none()
                && orm.is_none()
                && emissive.is_none()
                && has_image_extension(&norm)
                && assets.exists_path(&norm)
            {
                albedo = Some(norm.clone());
            }
            if albedo.is_some() || normal.is_some() || orm.is_some() || emissive.is_some() {
                let has_orm = orm.is_some();
                let def = PbrMaterialDef {
                    name: stem,
                    albedo_texture: albedo,
                    normal_texture: normal,
                    orm_texture: orm,
                    emissive_texture: emissive,
                    roughness_factor: if has_orm { 1.0 } else { 0.8 },
                    metallic_factor: if has_orm { 1.0 } else { 0.0 },
                    ..Default::default()
                };
                return (def, vec![norm], Vec::new(), false);
            }
        }

        // 3. Unresolved material key -> deterministic procedural fallback + warning.
        self.push_diagnostic(format!(
            "material kit AssetId({:#x}) not found; synthesizing procedural fallback",
            material_key.0
        ));
        (
            PbrMaterialDef {
                name: format!("fallback-{:#x}", material_key.0),
                ..Default::default()
            },
            Vec::new(),
            Vec::new(),
            true,
        )
    }

    fn push_diagnostic(&mut self, msg: String) {
        log::warn!("{msg}");
        self.diagnostics.push(msg);
    }
}

/// Validate and normalize a tangent-space normal map to SGL3D's OpenGL green-up (`+Y`),
/// full `(X, Y, +Z)` convention with double-flip protection against already-compiled `.ktx2`
/// cache/bundle textures (`PG-1`, `PROJ-4`).
///
/// Returns `true` if the green channel was inverted.
pub fn validate_and_fix_normal_map(
    image: &mut SglImage,
    path: &str,
    origin: AssetOrigin,
    is_ktx2: bool,
    flip_normal_green: bool,
    diagnostics: &mut Vec<String>,
) -> bool {
    let lower = path.to_ascii_lowercase();
    let looks_directx = lower.contains("directx")
        || lower.contains("dx_normal")
        || lower.contains("norm_dx")
        || lower.contains("_dx.")
        || lower.contains("-dx.");
    let compiled_ktx2 =
        is_ktx2 && matches!(origin, AssetOrigin::CompiledCache | AssetOrigin::Bundle);

    // Double-flip guard: `AssetCompiler` already flipped DirectX filenames during KTX2 compilation.
    let should_flip = if compiled_ktx2 {
        flip_normal_green
    } else {
        flip_normal_green || looks_directx
    };

    let mut did_flip = false;
    match image {
        SglImage::Rgba8(rgba) => {
            if should_flip {
                for px in rgba.pixels_mut() {
                    px.0[1] = 255u8.saturating_sub(px.0[1]);
                }
                did_flip = true;
                diagnostics.push(format!(
                    "flipped DirectX green-down normal map '{path}' to OpenGL green-up (+Y)"
                ));
            }

            let total_px = u64::from(rgba.width()) * u64::from(rgba.height());
            let mut sum_b = 0u64;
            let mut all_b_zero = true;
            for px in rgba.pixels() {
                let b = px.0[2];
                sum_b += u64::from(b);
                if b != 0 {
                    all_b_zero = false;
                }
            }
            if let Some(mean_b) = sum_b.checked_div(total_px)
                && mean_b < 96
            {
                if all_b_zero {
                    for px in rgba.pixels_mut() {
                        let nx = (f32::from(px.0[0]) / 255.0) * 2.0 - 1.0;
                        let ny = (f32::from(px.0[1]) / 255.0) * 2.0 - 1.0;
                        let nz = (1.0 - nx * nx - ny * ny).max(0.0).sqrt();
                        px.0[2] = ((nz * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                    diagnostics.push(format!(
                        "normal map '{path}' had B=0 (RG-only); reconstructed tangent-space +Z channel for SGL3D"
                    ));
                } else {
                    diagnostics.push(format!(
                        "normal map '{path}' has low mean blue channel ({mean_b} < 96); SGL3D expects full tangent-space (X, Y, +Z) normal maps"
                    ));
                }
            }
        }
        SglImage::Compressed(_) if should_flip => {
            diagnostics.push(format!(
                "compressed normal map '{path}' flagged for green-channel flip; re-encode as OpenGL green-up (+Y) KTX2"
            ));
        }
        _ => {}
    }

    did_flip
}

fn probe_map(assets: &AssetSource, stem: &str, suffixes: &[&str]) -> Option<String> {
    for suffix in suffixes {
        for ext in ["ktx2", "png", "jpg", "jpeg"] {
            let candidate = format!("{stem}_{suffix}.{ext}");
            if assets.exists_path(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn extract_texture_kit_stem(norm: &str) -> String {
    let mut base = norm;
    for ext in [".ktx2", ".png", ".jpg", ".jpeg"] {
        if let Some(stripped) = strip_suffix_ignore_ascii_case(base, ext) {
            base = stripped;
            break;
        }
    }
    for suffix in [
        "_albedo",
        "_basecolor",
        "_normal",
        "_nrm",
        "_orm",
        "_arm",
        "_emissive",
    ] {
        if let Some(stripped) = strip_suffix_ignore_ascii_case(base, suffix) {
            return stripped.to_string();
        }
    }
    base.to_string()
}

fn has_image_extension(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".ktx2")
        || ends_with_ignore_ascii_case(path, ".png")
        || ends_with_ignore_ascii_case(path, ".jpg")
        || ends_with_ignore_ascii_case(path, ".jpeg")
}

fn ends_with_ignore_ascii_case(s: &str, suffix: &str) -> bool {
    strip_suffix_ignore_ascii_case(s, suffix).is_some()
}

fn strip_suffix_ignore_ascii_case<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() < suffix.len() {
        return None;
    }
    let split = s.len() - suffix.len();
    if s[split..].eq_ignore_ascii_case(suffix) {
        Some(&s[..split])
    } else {
        None
    }
}

fn matches_default_terrain_material(mesh: &ChunkVisualMesh) -> bool {
    mesh.base_color == [1.0, 1.0, 1.0, 1.0]
        && (mesh.roughness - 0.85).abs() <= 1e-6
        && mesh.metallic.abs() <= 1e-6
        && mesh.emissive == [0.0, 0.0, 0.0]
        && (mesh.uv_scale[0] - 1.0).abs() <= 1e-6
        && (mesh.uv_scale[1] - 1.0).abs() <= 1e-6
        && !mesh.double_sided
        && !mesh.alpha_masked
        && mesh.emits_into_gi
}

fn effective_alpha_cutoff(def: &PbrMaterialDef, mesh: &ChunkVisualMesh) -> f32 {
    let raw = if mesh.alpha_masked && !def.alpha_masked {
        mesh.alpha_cutoff
    } else if def.alpha_masked && !mesh.alpha_masked {
        def.alpha_cutoff
    } else if (mesh.alpha_cutoff - 0.5).abs() > 1e-5 {
        mesh.alpha_cutoff
    } else {
        def.alpha_cutoff
    };
    sanitize_finite(raw, 0.5).clamp(0.001, 1.0)
}

fn kit_label(def: &PbrMaterialDef, key: AssetId) -> String {
    if def.name.is_empty() {
        format!("mycelium-kit-{:#x}", key.0)
    } else {
        def.name.clone()
    }
}

fn synthesize_fallback_albedo(
    key: AssetId,
    base_color: [f32; 4],
    kind: ProceduralFallbackKind,
) -> RgbaImage {
    let mut img = RgbaImage::new(FALLBACK_TEXTURE_SIZE, FALLBACK_TEXTURE_SIZE);
    match kind {
        ProceduralFallbackKind::Checkerboard => {
            let h = key.0.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let r = 96 + ((h & 0x7F) as u8);
            let g = 96 + (((h >> 8) & 0x7F) as u8);
            let b = 96 + (((h >> 16) & 0x7F) as u8);
            let a = Rgba([r, g, b, 255]);
            let b_col = Rgba([
                r.saturating_sub(48),
                g.saturating_sub(48),
                b.saturating_sub(48),
                255,
            ]);
            for y in 0..FALLBACK_TEXTURE_SIZE {
                for x in 0..FALLBACK_TEXTURE_SIZE {
                    let cell = ((x / 4) ^ (y / 4)) & 1;
                    img.put_pixel(x, y, if cell == 0 { a } else { b_col });
                }
            }
        }
        ProceduralFallbackKind::FlatPbr | ProceduralFallbackKind::None => {
            let px = Rgba([
                (sanitize_finite(base_color[0], 0.7).clamp(0.0, 1.0) * 255.0).round() as u8,
                (sanitize_finite(base_color[1], 0.7).clamp(0.0, 1.0) * 255.0).round() as u8,
                (sanitize_finite(base_color[2], 0.7).clamp(0.0, 1.0) * 255.0).round() as u8,
                (sanitize_finite(base_color[3], 1.0).clamp(0.0, 1.0) * 255.0).round() as u8,
            ]);
            for p in img.pixels_mut() {
                *p = px;
            }
        }
    }
    img
}

fn synthesize_fallback_normal() -> RgbaImage {
    RgbaImage::from_pixel(
        FALLBACK_TEXTURE_SIZE,
        FALLBACK_TEXTURE_SIZE,
        Rgba([128, 128, 255, 255]),
    )
}

fn synthesize_fallback_orm(roughness: f32, metallic: f32) -> RgbaImage {
    let rough_u8 = (roughness.clamp(0.0, 1.0) * 255.0).round() as u8;
    let metal_u8 = (metallic.clamp(0.0, 1.0) * 255.0).round() as u8;
    RgbaImage::from_pixel(
        FALLBACK_TEXTURE_SIZE,
        FALLBACK_TEXTURE_SIZE,
        Rgba([255, rough_u8, metal_u8, 255]),
    )
}

#[inline]
fn sanitize_finite(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

#[inline]
fn sanitize_nonzero_finite(v: f32, fallback: f32) -> f32 {
    if v.is_finite() && v.abs() > 1e-6 {
        v
    } else {
        fallback
    }
}

#[inline]
fn canon_f32_bits(v: f32) -> u32 {
    if v == 0.0 {
        0.0f32.to_bits()
    } else {
        v.to_bits()
    }
}
