//! Texture (`.png`, `.jpg`, `.ktx2`) and HDR environment (`.hdr`) ingestion (`PROJ-4`).

use std::f32::consts::{PI, TAU};
use std::io::{BufReader, Cursor};

use glam::Vec3;
use image::codecs::hdr::HdrDecoder;
use image::{DynamicImage, ImageDecoder};
use mycelium_protocol::{Severity, WireDiagnostic};
use serde::{Deserialize, Serialize};

use crate::assets::{AssetKind, IngestArtifactOutput, MAX_TEXTURE_DIM, stem_rel_path};

const PMREM_FACE_SIZE: u32 = 16;
const PMREM_MAGIC: &[u8; 8] = b"MYCEENV1";
const PMREM_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmremManifest {
    pub source_path: String,
    pub source_blake3_hex: String,
    pub source_width: u32,
    pub source_height: u32,
    pub face_size: u32,
    pub faces: u32,
    pub binary_artifact: String,
}

pub(crate) fn ingest_raster_image(
    rel_path: &str,
    inner_rel: &str,
    bytes: &[u8],
) -> Result<IngestArtifactOutput, String> {
    let img = image::load_from_memory(bytes)
        .map_err(|e| format!("failed to decode image `{rel_path}`: {e}"))?;
    let width = img.width();
    let height = img.height();
    if width == 0 || height == 0 || width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
        return Err(format!(
            "texture `{rel_path}` dimensions {width}x{height} out of valid 1..={MAX_TEXTURE_DIM} bounds"
        ));
    }

    let mut warnings = Vec::new();
    if !width.is_power_of_two() || !height.is_power_of_two() {
        warnings.push(WireDiagnostic {
            severity: Severity::Warning,
            message: format!(
                "texture `{rel_path}` dimensions {width}x{height} are not power-of-two"
            ),
            file: Some(rel_path.to_string()),
            line: None,
            column: None,
        });
    }

    let lower = rel_path.to_ascii_lowercase();
    let is_linear = is_linear_texture_name(&lower);
    let mut rgba = img.to_rgba8();

    if is_directx_texture_name(&lower) {
        warnings.push(WireDiagnostic {
            severity: Severity::Warning,
            message: format!(
                "DirectX green-down normal texture `{rel_path}` detected; flipped green channel to OpenGL green-up (+Y)"
            ),
            file: Some(rel_path.to_string()),
            line: None,
            column: None,
        });
        for px in rgba.pixels_mut() {
            px.0[1] = 255u8.saturating_sub(px.0[1]);
        }
    }

    let format = if is_linear {
        ktx2::Format::R8G8B8A8_UNORM
    } else {
        ktx2::Format::R8G8B8A8_SRGB
    };
    let mips = generate_rgba_mipmaps(rgba.width(), rgba.height(), rgba.into_raw(), !is_linear);
    let ktx2_bytes = encode_ktx2_2d(width, height, format, &mips)?;

    ktx2::Reader::new(&ktx2_bytes)
        .map_err(|e| format!("internal KTX2 validation failed for `{rel_path}`: {e}"))?;

    let ktx2_rel = format!("{}.ktx2", stem_rel_path(inner_rel));
    Ok(IngestArtifactOutput {
        kind: AssetKind::Texture,
        artifacts: vec![(ktx2_rel, ktx2_bytes)],
        warnings,
    })
}

pub(crate) fn ingest_ktx2(
    rel_path: &str,
    inner_rel: &str,
    bytes: &[u8],
) -> Result<IngestArtifactOutput, String> {
    let reader = ktx2::Reader::new(bytes).map_err(|e| format!("invalid KTX2 `{rel_path}`: {e}"))?;
    let header = reader.header();
    if header.pixel_width == 0
        || header.pixel_height == 0
        || header.pixel_width > MAX_TEXTURE_DIM
        || header.pixel_height > MAX_TEXTURE_DIM
    {
        return Err(format!(
            "KTX2 `{rel_path}` dimensions {}x{} out of valid 1..={MAX_TEXTURE_DIM} bounds",
            header.pixel_width, header.pixel_height
        ));
    }
    if reader.levels().count() == 0 {
        return Err(format!("KTX2 `{rel_path}` contains zero mip levels"));
    }

    Ok(IngestArtifactOutput {
        kind: AssetKind::Texture,
        artifacts: vec![(inner_rel.to_string(), bytes.to_vec())],
        warnings: Vec::new(),
    })
}

pub(crate) fn ingest_hdr(
    rel_path: &str,
    inner_rel: &str,
    bytes: &[u8],
    source_blake3_hex: &str,
) -> Result<IngestArtifactOutput, String> {
    let decoder = HdrDecoder::new(BufReader::new(Cursor::new(bytes)))
        .map_err(|e| format!("invalid HDR `{rel_path}`: {e}"))?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
        return Err(format!(
            "HDR `{rel_path}` dimensions {width}x{height} out of valid 1..={MAX_TEXTURE_DIM} bounds"
        ));
    }
    let dyn_img = DynamicImage::from_decoder(decoder)
        .map_err(|e| format!("failed to decode HDR `{rel_path}`: {e}"))?;
    let rgb = dyn_img.to_rgb32f();
    let pixels = rgb.as_raw();
    for (idx, val) in pixels.iter().enumerate() {
        if !val.is_finite() || *val < 0.0 {
            return Err(format!(
                "HDR `{rel_path}` contains non-finite or negative radiance at float index {idx}"
            ));
        }
    }

    let pmrem_bytes = precompute_pmrem_cubemap(width, height, pixels);
    let stem = stem_rel_path(inner_rel);
    let bin_rel = format!("{stem}.pmrem");
    let json_rel = format!("{stem}.pmrem.json");

    let manifest = PmremManifest {
        source_path: rel_path.to_string(),
        source_blake3_hex: source_blake3_hex.to_string(),
        source_width: width,
        source_height: height,
        face_size: PMREM_FACE_SIZE,
        faces: 6,
        binary_artifact: bin_rel.clone(),
    };
    let json_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("serializing PMREM manifest for `{rel_path}`: {e}"))?;

    Ok(IngestArtifactOutput {
        kind: AssetKind::Environment,
        artifacts: vec![(bin_rel, pmrem_bytes), (json_rel, json_bytes)],
        warnings: Vec::new(),
    })
}

fn is_linear_texture_name(lower: &str) -> bool {
    const LINEAR_HINTS: &[&str] = &[
        "normal",
        "norm",
        "nrm",
        "roughness",
        "rough",
        "metallic",
        "metal",
        "ao",
        "occlusion",
        "orm",
        "height",
        "disp",
        "mask",
        "linear",
    ];
    LINEAR_HINTS.iter().any(|h| lower.contains(h))
}

fn is_directx_texture_name(lower: &str) -> bool {
    lower.contains("directx")
        || lower.contains("dx_normal")
        || lower.contains("norm_dx")
        || lower.contains("_dx.")
        || lower.contains("-dx.")
}

fn generate_rgba_mipmaps(
    mut width: u32,
    mut height: u32,
    level0: Vec<u8>,
    srgb: bool,
) -> Vec<(u32, u32, Vec<u8>)> {
    let mut mips = vec![(width, height, level0)];
    while width > 1 || height > 1 {
        let next_w = (width / 2).max(1);
        let next_h = (height / 2).max(1);
        let prev = &mips.last().unwrap().2;
        let mut next = vec![0u8; (next_w as usize) * (next_h as usize) * 4];

        for ny in 0..next_h {
            for nx in 0..next_w {
                let sx0 = (nx * 2).min(width - 1);
                let sx1 = (nx * 2 + 1).min(width - 1);
                let sy0 = (ny * 2).min(height - 1);
                let sy1 = (ny * 2 + 1).min(height - 1);
                let coords = [(sx0, sy0), (sx1, sy0), (sx0, sy1), (sx1, sy1)];

                let mut accum = [0.0f32; 4];
                for (sx, sy) in coords {
                    let off = ((sy * width + sx) as usize) * 4;
                    for c in 0..3 {
                        let v = f32::from(prev[off + c]) / 255.0;
                        accum[c] += if srgb { srgb_to_linear(v) } else { v };
                    }
                    accum[3] += f32::from(prev[off + 3]) / 255.0;
                }
                let dst = ((ny * next_w + nx) as usize) * 4;
                for c in 0..3 {
                    let avg = accum[c] * 0.25;
                    let enc = if srgb { linear_to_srgb(avg) } else { avg };
                    next[dst + c] = (enc.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
                next[dst + 3] = ((accum[3] * 0.25).clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        mips.push((next_w, next_h, next));
        width = next_w;
        height = next_h;
    }
    mips
}

#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn encode_ktx2_2d(
    width: u32,
    height: u32,
    format: ktx2::Format,
    mips: &[(u32, u32, Vec<u8>)],
) -> Result<Vec<u8>, String> {
    let (dfd_basic, type_size) = ktx2::dfd::Basic::from_format(format)
        .map_err(|e| format!("failed to build KTX2 DFD: {e:?}"))?;
    let dfd_block = ktx2::dfd::Block::Basic(dfd_basic).to_vec();
    let dfd_total_len = 4u32 + dfd_block.len() as u32;

    let level_count = mips.len() as u32;
    let level_index_bytes = mips.len() * ktx2::LevelIndex::LENGTH;
    let dfd_offset = ktx2::Header::LENGTH + level_index_bytes;
    let mut cursor = align_up_4(dfd_offset + dfd_total_len as usize);

    // KTX2 specification stores mip levels smallest-to-largest in the file body,
    // while `level_index[0]` references the largest (base) level.
    let mut level_indices = vec![
        ktx2::LevelIndex {
            byte_offset: 0,
            byte_length: 0,
            uncompressed_byte_length: 0,
        };
        mips.len()
    ];
    for (rev_idx, (_, _, data)) in mips.iter().enumerate().rev() {
        cursor = align_up_4(cursor);
        let len = data.len() as u64;
        level_indices[rev_idx] = ktx2::LevelIndex {
            byte_offset: cursor as u64,
            byte_length: len,
            uncompressed_byte_length: len,
        };
        cursor += data.len();
    }

    let header = ktx2::Header {
        format: Some(format),
        type_size,
        pixel_width: width,
        pixel_height: height,
        pixel_depth: 0,
        layer_count: 0,
        face_count: 1,
        level_count,
        supercompression_scheme: None,
        index: ktx2::Index {
            dfd_byte_offset: dfd_offset as u32,
            dfd_byte_length: dfd_total_len,
            kvd_byte_offset: 0,
            kvd_byte_length: 0,
            sgd_byte_offset: 0,
            sgd_byte_length: 0,
        },
    };

    let mut out = Vec::with_capacity(cursor);
    out.extend_from_slice(&header.as_bytes());
    for li in &level_indices {
        out.extend_from_slice(&li.as_bytes());
    }
    out.resize(dfd_offset, 0);
    out.extend_from_slice(&dfd_total_len.to_le_bytes());
    out.extend_from_slice(&dfd_block);

    for (idx, (_, _, data)) in mips.iter().enumerate().rev() {
        let target_off = level_indices[idx].byte_offset as usize;
        out.resize(target_off, 0);
        out.extend_from_slice(data);
    }
    Ok(out)
}

#[inline]
fn align_up_4(v: usize) -> usize {
    (v + 3) & !3
}

fn precompute_pmrem_cubemap(width: u32, height: u32, equirect_rgb: &[f32]) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(8 + 12 + (6 * PMREM_FACE_SIZE * PMREM_FACE_SIZE * 3 * 4) as usize);
    out.extend_from_slice(PMREM_MAGIC);
    out.extend_from_slice(&PMREM_VERSION.to_le_bytes());
    out.extend_from_slice(&PMREM_FACE_SIZE.to_le_bytes());
    out.extend_from_slice(&6u32.to_le_bytes());

    const PHI_STEPS: usize = 8;
    const THETA_STEPS: usize = 4;

    for face in 0..6u32 {
        for y in 0..PMREM_FACE_SIZE {
            let v = ((y as f32 + 0.5) / (PMREM_FACE_SIZE as f32)) * 2.0 - 1.0;
            for x in 0..PMREM_FACE_SIZE {
                let u = ((x as f32 + 0.5) / (PMREM_FACE_SIZE as f32)) * 2.0 - 1.0;
                let normal = cubemap_dir(face, u, v).normalize();
                let up_ref = if normal.y.abs() < 0.999 {
                    Vec3::Y
                } else {
                    Vec3::X
                };
                let right = up_ref.cross(normal).normalize();
                let tangent_up = normal.cross(right);

                let mut irradiance = Vec3::ZERO;
                let mut weight_sum = 0.0f32;
                for p in 0..PHI_STEPS {
                    let phi = ((p as f32 + 0.5) / (PHI_STEPS as f32)) * TAU;
                    let (sin_p, cos_p) = phi.sin_cos();
                    for t in 0..THETA_STEPS {
                        let theta = ((t as f32 + 0.5) / (THETA_STEPS as f32)) * (PI * 0.45);
                        let (sin_t, cos_t) = theta.sin_cos();
                        let sample_dir =
                            right * (sin_t * cos_p) + tangent_up * (sin_t * sin_p) + normal * cos_t;
                        let rad = sample_equirect(width, height, equirect_rgb, sample_dir);
                        let w = cos_t * sin_t;
                        irradiance += rad * w;
                        weight_sum += w;
                    }
                }
                let final_rgb = if weight_sum > 0.0 {
                    irradiance / weight_sum
                } else {
                    sample_equirect(width, height, equirect_rgb, normal)
                };
                out.extend_from_slice(&final_rgb.x.to_le_bytes());
                out.extend_from_slice(&final_rgb.y.to_le_bytes());
                out.extend_from_slice(&final_rgb.z.to_le_bytes());
            }
        }
    }
    out
}

fn cubemap_dir(face: u32, u: f32, v: f32) -> Vec3 {
    match face {
        0 => Vec3::new(1.0, -v, -u),  // +X
        1 => Vec3::new(-1.0, -v, u),  // -X
        2 => Vec3::new(u, 1.0, v),    // +Y
        3 => Vec3::new(u, -1.0, -v),  // -Y
        4 => Vec3::new(u, -v, 1.0),   // +Z
        _ => Vec3::new(-u, -v, -1.0), // -Z
    }
}

fn sample_equirect(width: u32, height: u32, rgb: &[f32], dir: Vec3) -> Vec3 {
    let d = dir.normalize_or_zero();
    let u = (d.z.atan2(d.x) / TAU + 0.5).rem_euclid(1.0);
    let v = d.y.clamp(-1.0, 1.0).acos() / PI;
    let px = ((u * (width as f32)) as u32).min(width - 1);
    let py = ((v * (height as f32)) as u32).min(height - 1);
    let off = ((py * width + px) as usize) * 3;
    Vec3::new(rgb[off], rgb[off + 1], rgb[off + 2])
}
