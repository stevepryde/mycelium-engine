//! 3D model ingestion (`.glb` / `.gltf`) for `AssetCompiler` (`PROJ-3`).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use glam::Mat4;
use mycelium_protocol::{Severity, WireDiagnostic};
use serde::{Deserialize, Serialize};

use crate::assets::{AssetKind, IngestArtifactOutput, MAX_MESH_TRIANGLES, stem_rel_path};
use crate::assets_mesh::{
    MeshGeometry, append_transformed_geometry, build_spatial_lods, encode_mesh_binary,
    generate_mikktspace_tangents,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshLodManifest {
    pub level: u32,
    pub vertex_count: usize,
    pub triangle_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledMeshManifest {
    pub source_path: String,
    pub source_blake3_hex: String,
    pub generated_tangents: bool,
    pub flipped_green_channel: bool,
    pub flipped_normal_textures: Vec<String>,
    pub lods: Vec<MeshLodManifest>,
    pub collision_vertex_count: usize,
    pub collision_triangle_count: usize,
    pub binary_artifact: String,
}

pub(crate) fn ingest_glb_or_gltf(
    rel_path: &str,
    inner_rel: &str,
    full_path: &Path,
    bytes: &[u8],
    source_blake3_hex: &str,
) -> Result<IngestArtifactOutput, String> {
    let gltf = gltf::Gltf::from_slice(bytes)
        .map_err(|e| format!("failed to parse glTF/GLB `{rel_path}`: {e}"))?;
    let base_dir = full_path.parent();
    let buffers = gltf::import_buffers(&gltf.document, base_dir, gltf.blob)
        .map_err(|e| format!("failed to load buffers in `{rel_path}`: {e}"))?;

    validate_node_transforms(&gltf.document, rel_path)?;
    let node_transforms = collect_mesh_world_transforms(&gltf.document);

    let mut embedded_images: BTreeMap<usize, image::RgbaImage> = BTreeMap::new();
    for img in gltf.document.images() {
        if let Some(rgba) = decode_embedded_gltf_image(&img, base_dir, &buffers)? {
            embedded_images.insert(img.index(), rgba);
        }
    }

    let gltf_json_val = parse_gltf_json_value(bytes);
    let mut warnings = Vec::new();
    let mut flipped_normal_textures = Vec::new();
    let mut flipped_images: Vec<(String, u32, u32, Vec<u8>)> = Vec::new();
    let mut seen_flipped = HashSet::new();

    for mat in gltf.document.materials() {
        let Some(norm_tex) = mat.normal_texture() else {
            continue;
        };
        let tex = norm_tex.texture();
        let img = tex.source();
        let (is_dx, label) = detect_directx_normal(&mat, &tex, &img, gltf_json_val.as_ref());
        if is_dx && seen_flipped.insert(img.index()) {
            warnings.push(WireDiagnostic {
                severity: Severity::Warning,
                message: format!(
                    "DirectX green-down normal map `{label}` detected; OpenGL/Mycelium expects green-up (+Y) (flipped_green_channel = true)"
                ),
                file: Some(rel_path.to_string()),
                line: None,
                column: None,
            });
            flipped_normal_textures.push(label.clone());
            if let Some(rgba) = embedded_images.get_mut(&img.index()) {
                for px in rgba.pixels_mut() {
                    px.0[1] = 255u8.saturating_sub(px.0[1]);
                }
                flipped_images.push((label, rgba.width(), rgba.height(), rgba.as_raw().clone()));
            }
        }
    }

    let mut merged = MeshGeometry {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        tangents: Vec::new(),
        indices: Vec::new(),
    };
    let mut generated_tangents = false;

    for mesh in gltf.document.meshes() {
        let mut mesh_triangles = 0usize;
        let instances = node_transforms
            .get(&mesh.index())
            .map(Vec::as_slice)
            .unwrap_or(&[Mat4::IDENTITY]);

        for prim in mesh.primitives() {
            let (prim_geom, prim_gen_tangents) =
                extract_and_validate_primitive(rel_path, mesh.index(), &prim, &buffers)?;
            let prim_tris = prim_geom.indices.len() / 3;
            mesh_triangles = mesh_triangles.saturating_add(prim_tris);
            if mesh_triangles > MAX_MESH_TRIANGLES {
                return Err(format!(
                    "mesh #{} in `{rel_path}` exceeds LoadBudget ({mesh_triangles} > {MAX_MESH_TRIANGLES} triangles)",
                    mesh.index()
                ));
            }
            generated_tangents |= prim_gen_tangents;

            for &world_mat in instances {
                append_transformed_geometry(&mut merged, &prim_geom, world_mat);
            }
        }
    }

    if merged.indices.is_empty() {
        return Err(format!(
            "glTF/GLB `{rel_path}` contains no valid triangle geometry"
        ));
    }

    let lods = build_spatial_lods(&merged);
    let collision_positions = merged.positions.clone();
    let collision_indices = merged.indices.clone();

    let stem = stem_rel_path(inner_rel);
    let bin_rel = format!("{stem}.mesh.bin");
    let manifest_rel = format!("{stem}.mesh.json");

    let bin_bytes = encode_mesh_binary(
        &lods,
        &collision_positions,
        &collision_indices,
        &flipped_images,
    );
    let manifest = CompiledMeshManifest {
        source_path: rel_path.to_string(),
        source_blake3_hex: source_blake3_hex.to_string(),
        generated_tangents,
        flipped_green_channel: !flipped_normal_textures.is_empty(),
        flipped_normal_textures,
        lods: lods
            .iter()
            .enumerate()
            .map(|(i, lod)| MeshLodManifest {
                level: i as u32,
                vertex_count: lod.positions.len(),
                triangle_count: lod.indices.len() / 3,
            })
            .collect(),
        collision_vertex_count: collision_positions.len(),
        collision_triangle_count: collision_indices.len() / 3,
        binary_artifact: bin_rel.clone(),
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("serializing mesh manifest for `{rel_path}`: {e}"))?;

    Ok(IngestArtifactOutput {
        kind: AssetKind::Mesh,
        artifacts: vec![(bin_rel, bin_bytes), (manifest_rel, manifest_bytes)],
        warnings,
    })
}

fn validate_node_transforms(doc: &gltf::Document, rel_path: &str) -> Result<(), String> {
    for node in doc.nodes() {
        let matrix = node.transform().matrix();
        for col in matrix {
            for val in col {
                if !val.is_finite() {
                    return Err(format!(
                        "node #{} in `{rel_path}` has non-finite transform matrix",
                        node.index()
                    ));
                }
            }
        }
        let (t, r, s) = node.transform().decomposed();
        if !t
            .iter()
            .chain(r.iter())
            .chain(s.iter())
            .all(|v| v.is_finite())
        {
            return Err(format!(
                "node #{} in `{rel_path}` has non-finite TRS transform",
                node.index()
            ));
        }
    }
    Ok(())
}

fn collect_mesh_world_transforms(doc: &gltf::Document) -> BTreeMap<usize, Vec<Mat4>> {
    let mut out: BTreeMap<usize, Vec<Mat4>> = BTreeMap::new();
    let mut visited = HashSet::new();

    fn walk(
        node: &gltf::Node<'_>,
        parent: Mat4,
        out: &mut BTreeMap<usize, Vec<Mat4>>,
        visited: &mut HashSet<usize>,
    ) {
        if !visited.insert(node.index()) {
            return;
        }
        let local = Mat4::from_cols_array_2d(&node.transform().matrix());
        let world = parent * local;
        if let Some(mesh) = node.mesh() {
            out.entry(mesh.index()).or_default().push(world);
        }
        for child in node.children() {
            walk(&child, world, out, visited);
        }
    }

    for scene in doc.scenes() {
        for node in scene.nodes() {
            walk(&node, Mat4::IDENTITY, &mut out, &mut visited);
        }
    }
    out
}

fn decode_embedded_gltf_image(
    img: &gltf::Image<'_>,
    base_dir: Option<&Path>,
    buffers: &[gltf::buffer::Data],
) -> Result<Option<image::RgbaImage>, String> {
    match img.source() {
        gltf::image::Source::View { view, .. } => {
            let buf = buffers
                .get(view.buffer().index())
                .ok_or_else(|| format!("image #{} references missing buffer", img.index()))?;
            let end = view.offset().saturating_add(view.length());
            let slice = buf
                .0
                .get(view.offset()..end)
                .ok_or_else(|| format!("image #{} view out of buffer bounds", img.index()))?;
            let decoded = image::load_from_memory(slice)
                .map_err(|e| format!("failed to decode embedded image #{}: {e}", img.index()))?;
            Ok(Some(decoded.to_rgba8()))
        }
        gltf::image::Source::Uri { uri, .. } => {
            if let Some(rest) = uri.strip_prefix("data:")
                && let Some((_, b64)) = rest.split_once(";base64,")
            {
                let raw = BASE64
                    .decode(b64)
                    .map_err(|e| format!("invalid base64 image URI: {e}"))?;
                let decoded = image::load_from_memory(&raw)
                    .map_err(|e| format!("failed to decode data URI image: {e}"))?;
                return Ok(Some(decoded.to_rgba8()));
            }
            if let Some(base) = base_dir {
                let candidate = base.join(uri);
                if candidate.is_file()
                    && let Ok(bytes) = std::fs::read(&candidate)
                    && let Ok(decoded) = image::load_from_memory(&bytes)
                {
                    return Ok(Some(decoded.to_rgba8()));
                }
            }
            Ok(None)
        }
    }
}

fn parse_gltf_json_value(bytes: &[u8]) -> Option<serde_json::Value> {
    if bytes.len() >= 20 && &bytes[0..4] == b"glTF" {
        let chunk_len = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
        if &bytes[16..20] == b"JSON" {
            let slice = bytes.get(20..20usize.saturating_add(chunk_len))?;
            return serde_json::from_slice(slice).ok();
        }
        return None;
    }
    serde_json::from_slice(bytes).ok()
}

fn detect_directx_normal(
    mat: &gltf::Material<'_>,
    tex: &gltf::Texture<'_>,
    img: &gltf::Image<'_>,
    json_root: Option<&serde_json::Value>,
) -> (bool, String) {
    let mut candidates = Vec::new();
    if let gltf::image::Source::Uri { uri, .. } = img.source() {
        candidates.push(uri.to_string());
    }
    if let Some(name) = img.name() {
        candidates.push(name.to_string());
    }
    if let Some(name) = tex.name() {
        candidates.push(name.to_string());
    }
    if let Some(name) = mat.name() {
        candidates.push(name.to_string());
    }

    let label = candidates
        .first()
        .cloned()
        .unwrap_or_else(|| format!("texture_{}", tex.index()));

    let name_hit = candidates.iter().any(|s| {
        let lower = s.to_ascii_lowercase();
        lower.contains("directx") || lower.contains("dx_normal") || lower.contains("norm_dx")
    });
    let extras_hit = json_root.is_some_and(|root| {
        mat.index()
            .is_some_and(|i| json_extras_is_directx(root, "materials", i))
            || json_extras_is_directx(root, "textures", tex.index())
            || json_extras_is_directx(root, "images", img.index())
    });

    (name_hit || extras_hit, label)
}

fn json_extras_is_directx(root: &serde_json::Value, array_key: &str, index: usize) -> bool {
    root.get(array_key)
        .and_then(|arr| arr.get(index))
        .and_then(|item| item.get("extras"))
        .and_then(|extras| extras.get("normal_convention"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("directx"))
}

fn extract_and_validate_primitive(
    rel_path: &str,
    mesh_idx: usize,
    prim: &gltf::Primitive<'_>,
    buffers: &[gltf::buffer::Data],
) -> Result<(MeshGeometry, bool), String> {
    let reader = prim.reader(|buffer| buffers.get(buffer.index()).map(|b| b.0.as_slice()));

    let positions: Vec<[f32; 3]> = reader
        .read_positions()
        .ok_or_else(|| format!("mesh #{mesh_idx} in `{rel_path}` missing POSITION attribute"))?
        .collect();
    if positions.is_empty() {
        return Err(format!("mesh #{mesh_idx} in `{rel_path}` has 0 vertices"));
    }
    validate_finite_vecs(&positions, rel_path, mesh_idx, "POSITION")?;

    let has_normals = reader.read_normals().is_some();
    let normals: Vec<[f32; 3]> = if let Some(iter) = reader.read_normals() {
        let vec: Vec<[f32; 3]> = iter.collect();
        if vec.len() != positions.len() {
            return Err(format!(
                "mesh #{mesh_idx} in `{rel_path}` NORMAL count mismatch"
            ));
        }
        validate_finite_vecs(&vec, rel_path, mesh_idx, "NORMAL")?;
        vec
    } else {
        vec![[0.0, 1.0, 0.0]; positions.len()]
    };

    let has_uvs = reader.read_tex_coords(0).is_some();
    let uvs: Vec<[f32; 2]> = if let Some(tc) = reader.read_tex_coords(0) {
        let vec: Vec<[f32; 2]> = tc.into_f32().collect();
        if vec.len() != positions.len() {
            return Err(format!(
                "mesh #{mesh_idx} in `{rel_path}` TEXCOORD_0 count mismatch"
            ));
        }
        validate_finite_vecs(&vec, rel_path, mesh_idx, "TEXCOORD_0")?;
        vec
    } else {
        vec![[0.0, 0.0]; positions.len()]
    };

    let explicit_tangents: Option<Vec<[f32; 4]>> = if let Some(iter) = reader.read_tangents() {
        let vec: Vec<[f32; 4]> = iter.collect();
        if vec.len() != positions.len() {
            return Err(format!(
                "mesh #{mesh_idx} in `{rel_path}` TANGENT count mismatch"
            ));
        }
        validate_finite_vecs(&vec, rel_path, mesh_idx, "TANGENT")?;
        Some(vec)
    } else {
        None
    };

    // Validate 4-bone skinning weights if present.
    if prim.get(&gltf::Semantic::Joints(0)).is_some()
        || prim.get(&gltf::Semantic::Weights(0)).is_some()
    {
        let joints_count = reader
            .read_joints(0)
            .ok_or_else(|| format!("mesh #{mesh_idx} in `{rel_path}` missing JOINTS_0"))?
            .into_u16()
            .count();
        let weights: Vec<[f32; 4]> = reader
            .read_weights(0)
            .ok_or_else(|| format!("mesh #{mesh_idx} in `{rel_path}` missing WEIGHTS_0"))?
            .into_f32()
            .collect();
        if joints_count != positions.len() || weights.len() != positions.len() {
            return Err(format!(
                "mesh #{mesh_idx} in `{rel_path}` skinning attribute count mismatch"
            ));
        }
        for (vi, w) in weights.iter().enumerate() {
            if !w.iter().all(|v| v.is_finite() && *v >= 0.0) {
                return Err(format!(
                    "mesh #{mesh_idx} vertex #{vi} in `{rel_path}` has negative or non-finite skin weight"
                ));
            }
            if w[0] + w[1] + w[2] + w[3] <= 0.0 {
                return Err(format!(
                    "mesh #{mesh_idx} vertex #{vi} in `{rel_path}` has zero skin weight sum"
                ));
            }
        }
    }

    let raw_indices: Vec<u32> = if let Some(idx_reader) = reader.read_indices() {
        idx_reader.into_u32().collect()
    } else {
        (0..positions.len() as u32).collect()
    };
    for &idx in &raw_indices {
        if idx as usize >= positions.len() {
            return Err(format!(
                "mesh #{mesh_idx} in `{rel_path}` has out-of-range index {idx}"
            ));
        }
    }

    let indices = triangulate_indices(prim.mode(), &raw_indices, rel_path, mesh_idx)?;
    if let Some(tangents) = explicit_tangents {
        return Ok((
            MeshGeometry {
                positions,
                normals,
                uvs,
                tangents,
                indices,
            },
            false,
        ));
    }

    if has_normals && has_uvs {
        let geom = generate_mikktspace_tangents(positions, normals, uvs, indices)?;
        Ok((geom, true))
    } else {
        let tangents = vec![[1.0, 0.0, 0.0, 1.0]; positions.len()];
        Ok((
            MeshGeometry {
                positions,
                normals,
                uvs,
                tangents,
                indices,
            },
            false,
        ))
    }
}

fn validate_finite_vecs<const N: usize>(
    vecs: &[[f32; N]],
    rel_path: &str,
    mesh_idx: usize,
    attr: &str,
) -> Result<(), String> {
    for (vi, arr) in vecs.iter().enumerate() {
        if !arr.iter().all(|v| v.is_finite()) {
            return Err(format!(
                "mesh #{mesh_idx} vertex #{vi} in `{rel_path}` has non-finite {attr}"
            ));
        }
    }
    Ok(())
}

fn triangulate_indices(
    mode: gltf::mesh::Mode,
    raw: &[u32],
    rel_path: &str,
    mesh_idx: usize,
) -> Result<Vec<u32>, String> {
    match mode {
        gltf::mesh::Mode::Triangles => {
            if !raw.len().is_multiple_of(3) {
                return Err(format!(
                    "mesh #{mesh_idx} in `{rel_path}` triangle index count not divisible by 3"
                ));
            }
            Ok(raw.to_vec())
        }
        gltf::mesh::Mode::TriangleStrip if raw.len() >= 3 => {
            let mut tris = Vec::with_capacity((raw.len() - 2) * 3);
            for i in 0..raw.len() - 2 {
                if i % 2 == 0 {
                    tris.extend_from_slice(&[raw[i], raw[i + 1], raw[i + 2]]);
                } else {
                    tris.extend_from_slice(&[raw[i + 1], raw[i], raw[i + 2]]);
                }
            }
            Ok(tris)
        }
        gltf::mesh::Mode::TriangleFan if raw.len() >= 3 => {
            let mut tris = Vec::with_capacity((raw.len() - 2) * 3);
            for i in 1..raw.len() - 1 {
                tris.extend_from_slice(&[raw[0], raw[i], raw[i + 1]]);
            }
            Ok(tris)
        }
        other => Err(format!(
            "mesh #{mesh_idx} in `{rel_path}` unsupported primitive mode {other:?}"
        )),
    }
}
