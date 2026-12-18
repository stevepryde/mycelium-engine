//! Offline `.wgsl` syntax, contract, and `SHADER_LOOP_BUDGET` validation (`PROJ-2`, `REN-9`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sgl_3d::shader::SHADER_LOOP_BUDGET;

use crate::wgsl_lex::{
    Tok, TokKind, check_balanced_delimiters, eval_const_int, find_top_semicolon, parse_counted_for,
    skip_delim, tokenize,
};

/// Recursively validate all `*.wgsl` files under `project_root/shaders` against WGSL syntax,
/// SGL-3D shader/effect contracts, and [`SHADER_LOOP_BUDGET`] (`256`).
pub fn validate_wgsl_shaders_dir(project_root: &Path) -> Result<usize, String> {
    let shaders_dir = project_root.join("shaders");
    if !shaders_dir.is_dir() {
        return Ok(0);
    }
    let mut files = Vec::new();
    collect_wgsl_files(&shaders_dir, &mut files)?;
    files.sort();
    for file in &files {
        let rel = file
            .strip_prefix(project_root)
            .unwrap_or(file)
            .display()
            .to_string();
        let src = std::fs::read_to_string(file).map_err(|e| format!("reading {rel}: {e}"))?;
        validate_wgsl_source(&rel, &src)?;
    }
    Ok(files.len())
}

/// Validate a single WGSL shader string (`label` is used in diagnostics).
pub fn validate_wgsl_source(label: &str, src: &str) -> Result<(), String> {
    let toks = tokenize(label, src)?;
    if toks.is_empty() {
        return Err(format!("{label}:1:1: WGSL file is empty"));
    }
    check_balanced_delimiters(label, &toks)?;
    validate_module(label, &toks)?;
    if let Some(header) = src
        .lines()
        .next()
        .and_then(|l| l.strip_prefix(mycelium_schema::SurfaceOptions::PREFIX))
    {
        let options: mycelium_schema::SurfaceOptions = ron::from_str(header).map_err(|e| {
            let col = mycelium_schema::SurfaceOptions::PREFIX.len() + e.span.start.col;
            format!("{label}:1:{col}: {}", e.code)
        })?;
        options.validate().map_err(|e| format!("{label}:1:1: {e}"))?;
        if !options.resources.is_empty() {
            validate_resource_shader(label, src, &options.resources)?;
        }
    }
    Ok(())
}

struct ValidationGpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
}

fn shared_validation_gpu() -> Option<&'static Mutex<ValidationGpu>> {
    static GPU: OnceLock<Option<Mutex<ValidationGpu>>> = OnceLock::new();
    GPU.get_or_init(|| {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).ok()?;
        let (device, queue) = pollster::block_on(adapter.request_device(
            &sgl_3d::graphics_device::device_descriptor(
                &adapter,
                wgpu::ExperimentalFeatures::disabled(),
            ),
        ))
        .ok()?;
        Some(Mutex::new(ValidationGpu { device, queue }))
    })
    .as_ref()
}

fn format_scene_shader_error(label: &str, err: sgl_3d::SceneError) -> String {
    match err {
        sgl_3d::SceneError::Shader(sgl_3d::shader::ShaderError::Parse {
            message,
            line,
            column,
        }) if line > 0 => format!("{label}:{line}:{}: {message}", column.max(1)),
        other => format!("{label}:1:1: {other}"),
    }
}

// Only shaders using generated storage accessors need an SGL scene for type checking.
fn validate_resource_shader(label: &str, src: &str, slots: &[String]) -> Result<(), String> {
    let Some(gpu_lock) = shared_validation_gpu() else {
        // On headless machines with no hardware or software wgpu adapter, lexical and
        // header validation above have already succeeded; do not report missing GPU as invalid WGSL.
        return Ok(());
    };
    let gpu = gpu_lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut scene = sgl_3d::Scene::new(&gpu.device, &gpu.queue);
    let mut ids = Vec::with_capacity(slots.len());
    let mut temp_masked_field = None;
    for slot in slots {
        let id = if slot == "ocean" {
            scene.add_ocean(Default::default())
        } else if slot == "water_shore" {
            let fid = if let Some(existing) = temp_masked_field {
                existing
            } else {
                let fid = scene
                    .add_water_field(
                        sgl_3d::WaterField {
                            resolution: 2,
                            ..Default::default()
                        },
                        &[true, false, false, false],
                    )
                    .map_err(|e| format_scene_shader_error(label, e))?;
                temp_masked_field = Some(fid);
                fid
            };
            Ok(scene
                .water_shore(fid)
                .map_err(|e| format_scene_shader_error(label, e))?
                .expect("masked water field exposes shore distance"))
        } else {
            scene.add_water_field(
                sgl_3d::WaterField {
                    resolution: 2,
                    ..Default::default()
                },
                &[],
            )
        }
        .map_err(|e| format_scene_shader_error(label, e))?;
        ids.push(id);
    }
    scene
        .add_shader(
            sgl_3d::ShaderSource {
                label: label.into(),
                wgsl: src.into(),
            }
            .with_resources(ids),
        )
        .map_err(|e| format_scene_shader_error(label, e))?;
    Ok(())
}

fn collect_wgsl_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("reading {}: {e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("reading {}: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("stat {}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_wgsl_files(&path, out)?;
        } else if meta.is_file()
            && path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("wgsl"))
        {
            out.push(path);
        }
    }
    Ok(())
}

struct FnDecl {
    name: String,
    line: u32,
    col: u32,
    is_fragment: bool,
    is_entry: bool,
    body_start: usize,
    body_end: usize,
}

fn validate_module(label: &str, toks: &[Tok]) -> Result<(), String> {
    if let Some(first) = toks.first()
        && matches!(first.as_word(), Some("enable" | "requires" | "diagnostic"))
    {
        return Err(format!(
            "{label}:{}:{}: directive `{}` is forbidden in SGL3D shader modules",
            first.line,
            first.col,
            first.as_word().unwrap_or("")
        ));
    }

    let mut structs = BTreeSet::new();
    let mut consts: BTreeMap<String, i64> = BTreeMap::new();
    let mut fns: Vec<FnDecl> = Vec::new();
    let mut pending_attrs: Vec<String> = Vec::new();
    let mut i = 0usize;

    while i < toks.len() {
        if toks[i].is_mark('@') {
            let attr = toks.get(i + 1).and_then(Tok::as_word).ok_or_else(|| {
                format!(
                    "{label}:{}:{}: expected attribute identifier after `@`",
                    toks[i].line, toks[i].col
                )
            })?;
            pending_attrs.push(attr.to_string());
            i += 2;
            if toks.get(i).is_some_and(|t| t.is_mark('(')) {
                i = skip_delim(toks, i, '(', ')') + 1;
            }
        } else if toks[i].is_word("struct") {
            pending_attrs.clear();
            let name_tok = toks.get(i + 1).ok_or_else(|| {
                format!(
                    "{label}:{}:{}: expected struct name",
                    toks[i].line, toks[i].col
                )
            })?;
            let name = name_tok.as_word().ok_or_else(|| {
                format!(
                    "{label}:{}:{}: invalid struct name",
                    name_tok.line, name_tok.col
                )
            })?;
            structs.insert(name.to_string());
            let j = i + 2;
            if !toks.get(j).is_some_and(|t| t.is_mark('{')) {
                return Err(format!(
                    "{label}:{}:{}: expected `{{` after `struct {name}`",
                    name_tok.line, name_tok.col
                ));
            }
            i = skip_delim(toks, j, '{', '}') + 1;
        } else if toks[i].is_word("const") || toks[i].is_word("alias") {
            let is_const = toks[i].is_word("const");
            pending_attrs.clear();
            let semi = find_top_semicolon(toks, i + 1).ok_or_else(|| {
                format!(
                    "{label}:{}:{}: missing `;` in declaration",
                    toks[i].line, toks[i].col
                )
            })?;
            if is_const
                && let Some(name) = toks.get(i + 1).and_then(Tok::as_word)
                && let Some(eq) = (i + 2..semi).find(|&k| toks[k].is_mark('='))
                && let Some(val) = eval_const_int(&toks[eq + 1..semi], &consts)
            {
                consts.insert(name.to_string(), val);
            }
            i = semi + 1;
        } else if toks[i].is_word("override") || toks[i].is_word("var") {
            let kind = if pending_attrs
                .iter()
                .any(|a| matches!(a.as_str(), "group" | "binding"))
            {
                "binding"
            } else {
                toks[i].as_word().unwrap_or("var")
            };
            return Err(format!(
                "{label}:{}:{}: forbidden module-scope `{kind}`",
                toks[i].line, toks[i].col
            ));
        } else if toks[i].is_word("fn") {
            let name_tok = toks.get(i + 1).ok_or_else(|| {
                format!(
                    "{label}:{}:{}: expected function name after `fn`",
                    toks[i].line, toks[i].col
                )
            })?;
            let name = name_tok.as_word().ok_or_else(|| {
                format!(
                    "{label}:{}:{}: invalid function name",
                    name_tok.line, name_tok.col
                )
            })?;
            let is_fragment = pending_attrs.iter().any(|a| a == "fragment");
            let is_entry = pending_attrs
                .iter()
                .any(|a| matches!(a.as_str(), "vertex" | "fragment" | "compute"));
            pending_attrs.clear();
            let mut j = i + 2;
            if !toks.get(j).is_some_and(|t| t.is_mark('(')) {
                return Err(format!(
                    "{label}:{}:{}: expected `(` for `fn {name}`",
                    name_tok.line, name_tok.col
                ));
            }
            j = skip_delim(toks, j, '(', ')') + 1;
            while j < toks.len() && !toks[j].is_mark('{') {
                if toks[j].is_mark(';') {
                    return Err(format!(
                        "{label}:{}:{}: expected `{{` for `fn {name}`",
                        toks[j].line, toks[j].col
                    ));
                }
                j += 1;
            }
            if j >= toks.len() {
                return Err(format!(
                    "{label}:{}:{}: missing `{{` for `fn {name}`",
                    name_tok.line, name_tok.col
                ));
            }
            let body_end = skip_delim(toks, j, '{', '}');
            fns.push(FnDecl {
                name: name.to_string(),
                line: name_tok.line,
                col: name_tok.col,
                is_fragment,
                is_entry,
                body_start: j + 1,
                body_end,
            });
            i = body_end + 1;
        } else {
            let disp = match &toks[i].kind {
                TokKind::Word(w) | TokKind::Op(w) => w.clone(),
                TokKind::Mark(c) => c.to_string(),
            };
            return Err(format!(
                "{label}:{}:{}: unexpected top-level token `{disp}`",
                toks[i].line, toks[i].col
            ));
        }
    }

    let fn_names: BTreeSet<&str> = fns.iter().map(|f| f.name.as_str()).collect();
    let has_entry = fns.iter().any(|f| f.is_entry);
    let is_surface = !has_entry
        && structs.contains("ShaderParams")
        && fn_names.contains("material_vertex")
        && fn_names.contains("material_surface");
    let is_hdr = !has_entry && structs.contains("EffectParams") && fn_names.contains("hdr_effect");
    let is_sky_layer =
        !has_entry && structs.contains("SkyLayerParams") && fn_names.contains("sky_layer");
    let is_ray_emission =
        !has_entry && structs.contains("RayEmissionParams") && fn_names.contains("ray_emission");
    let is_postfx = fns.iter().any(|f| f.is_fragment && f.name == "fs_main");
    if !is_surface && !is_hdr && !is_sky_layer && !is_ray_emission && !is_postfx {
        return Err(format!(
            "{label}:{}:{}: shader must define surface (`ShaderParams`, `material_vertex`, `material_surface`), HDR effect (`EffectParams`, `hdr_effect`), sky layer (`SkyLayerParams`, `sky_layer`), ray emission (`RayEmissionParams`, `ray_emission`), or `@fragment fn fs_main`",
            toks[0].line, toks[0].col
        ));
    }

    let fn_map: BTreeMap<&str, &FnDecl> = fns.iter().map(|f| (f.name.as_str(), f)).collect();
    let mut cache: BTreeMap<String, u64> = BTreeMap::new();
    for f in &fns {
        let mut visiting = BTreeSet::new();
        let iters =
            count_fn_iterations(label, f, toks, &consts, &fn_map, &mut cache, &mut visiting)?;
        if iters > SHADER_LOOP_BUDGET {
            return Err(format!(
                "{label}:{}:{}: function `{}` makes {iters} loop iterations, exceeding SHADER_LOOP_BUDGET ({SHADER_LOOP_BUDGET})",
                f.line, f.col, f.name
            ));
        }
    }
    Ok(())
}

fn count_fn_iterations(
    label: &str,
    f: &FnDecl,
    toks: &[Tok],
    consts: &BTreeMap<String, i64>,
    fn_map: &BTreeMap<&str, &FnDecl>,
    cache: &mut BTreeMap<String, u64>,
    visiting: &mut BTreeSet<String>,
) -> Result<u64, String> {
    if let Some(&cached) = cache.get(&f.name) {
        return Ok(cached);
    }
    if !visiting.insert(f.name.clone()) {
        return Err(format!(
            "{label}:{}:{}: recursive call in `{}`",
            f.line, f.col, f.name
        ));
    }
    let total = count_block_iterations(
        label,
        &f.name,
        &toks[f.body_start..f.body_end],
        toks,
        consts,
        fn_map,
        cache,
        visiting,
    )?;
    visiting.remove(&f.name);
    cache.insert(f.name.clone(), total);
    Ok(total)
}

#[allow(clippy::too_many_arguments)]
fn count_block_iterations(
    label: &str,
    fn_name: &str,
    body: &[Tok],
    all_toks: &[Tok],
    consts: &BTreeMap<String, i64>,
    fn_map: &BTreeMap<&str, &FnDecl>,
    cache: &mut BTreeMap<String, u64>,
    visiting: &mut BTreeSet<String>,
) -> Result<u64, String> {
    let mut total = 0u64;
    let mut i = 0usize;
    while i < body.len() {
        if body[i].is_word("discard") {
            return Err(format!(
                "{label}:{}:{}: `discard` is forbidden in `{fn_name}`",
                body[i].line, body[i].col
            ));
        }
        if body[i].is_word("while") || body[i].is_word("loop") {
            return Err(format!(
                "{label}:{}:{}: unbounded `{}` loop in `{fn_name}` violates SHADER_LOOP_BUDGET ({SHADER_LOOP_BUDGET})",
                body[i].line,
                body[i].col,
                body[i].as_word().unwrap_or("loop")
            ));
        }
        if body[i].is_word("for") {
            let po = i + 1;
            if !body.get(po).is_some_and(|t| t.is_mark('(')) {
                return Err(format!(
                    "{label}:{}:{}: expected `(` after `for`",
                    body[i].line, body[i].col
                ));
            }
            let pc = skip_delim(body, po, '(', ')');
            let bo = pc + 1;
            if !body.get(bo).is_some_and(|t| t.is_mark('{')) {
                return Err(format!(
                    "{label}:{}:{}: expected `{{` for `for` body",
                    body[i].line, body[i].col
                ));
            }
            let bc = skip_delim(body, bo, '{', '}');
            let count = parse_counted_for(
                label,
                fn_name,
                &body[po + 1..pc],
                body[i].line,
                body[i].col,
                consts,
                SHADER_LOOP_BUDGET,
            )?;
            let inner = count_block_iterations(
                label,
                fn_name,
                &body[bo + 1..bc],
                all_toks,
                consts,
                fn_map,
                cache,
                visiting,
            )?;
            total = total.saturating_add(count.saturating_mul(inner.max(1)));
            i = bc + 1;
            continue;
        }
        if body[i].is_word("if") {
            let mut j = i + 1;
            while j < body.len() && !body[j].is_mark('{') {
                j += 1;
            }
            if j >= body.len() {
                return Err(format!(
                    "{label}:{}:{}: expected `{{` after `if`",
                    body[i].line, body[i].col
                ));
            }
            let ae = skip_delim(body, j, '{', '}');
            let mut branch_max = count_block_iterations(
                label,
                fn_name,
                &body[j + 1..ae],
                all_toks,
                consts,
                fn_map,
                cache,
                visiting,
            )?;
            let mut next = ae + 1;
            if body.get(next).is_some_and(|t| t.is_word("else")) {
                if body.get(next + 1).is_some_and(|t| t.is_mark('{')) {
                    let re = skip_delim(body, next + 1, '{', '}');
                    let rej = count_block_iterations(
                        label,
                        fn_name,
                        &body[next + 2..re],
                        all_toks,
                        consts,
                        fn_map,
                        cache,
                        visiting,
                    )?;
                    branch_max = branch_max.max(rej);
                    next = re + 1;
                } else {
                    next += 1;
                }
            }
            total = total.saturating_add(branch_max);
            i = next;
            continue;
        }
        if body[i].is_mark('{') {
            let close = skip_delim(body, i, '{', '}');
            let inner = count_block_iterations(
                label,
                fn_name,
                &body[i + 1..close],
                all_toks,
                consts,
                fn_map,
                cache,
                visiting,
            )?;
            total = total.saturating_add(inner);
            i = close + 1;
            continue;
        }
        if let Some(callee) = body[i].as_word()
            && body.get(i + 1).is_some_and(|t| t.is_mark('('))
            && let Some(&target_fn) = fn_map.get(callee)
        {
            total = total.saturating_add(count_fn_iterations(
                label, target_fn, all_toks, consts, fn_map, cache, visiting,
            )?);
        }
        i += 1;
    }
    Ok(total)
}

#[test]
fn resource_shader_validation_checks_generated_accessor_signatures() {
    let src = r#"// mycelium: (resources:["ocean","water_field"])
struct ShaderParams { unused:vec4<f32>, }
fn material_vertex(v:MaterialVertex,ctx:VertexContext,p:ShaderParams)->MaterialVertex {
 var out=v;
 out.position+=shader_vertex_0(ctx,v.position,v.uv.x).displacement;
 out.position.y+=shader_vertex_1(ctx,0u).x;
 return out;
}
fn material_surface(s:MaterialSurface,ctx:SurfaceContext,p:ShaderParams)->MaterialSurface{return s;}"#;
    validate_wgsl_source("sea.wgsl", src).unwrap();
    let wrong_slot = src.replace("shader_vertex_1", "shader_vertex_0");
    assert!(validate_wgsl_source("sea.wgsl", &wrong_slot).is_err());

    let shore_src = r#"// mycelium: (resources:["water_field","water_shore"])
struct ShaderParams { unused:vec4<f32>, }
fn material_vertex(v:MaterialVertex,ctx:VertexContext,p:ShaderParams)->MaterialVertex {
 var out=v;
 out.position.y+=shader_vertex_0(ctx,0u).x;
 return out;
}
fn material_surface(s:MaterialSurface,ctx:SurfaceContext,p:ShaderParams)->MaterialSurface {
 let d = shader_input_1(vec2u(0u, 0u)).x;
 var out = s;
 out.roughness = clamp(d, 0.05, 1.0);
 return out;
}"#;
    validate_wgsl_source("shore.wgsl", shore_src).unwrap();

    let sky_src = r#"
struct SkyLayerParams { strength: f32 }
fn sky_layer(base_sky: vec3f, ctx: SkyLayerContext, params: SkyLayerParams) -> vec3f {
    return base_sky + vec3f(params.strength);
}"#;
    validate_wgsl_source("sky.wgsl", sky_src).unwrap();

    let ray_emit_src = r#"
struct RayEmissionParams { color: vec4f }
fn ray_emission(uv: vec2f, ctx: RayEmissionContext, p: RayEmissionParams) -> vec3f {
    return p.color.rgb;
}"#;
    validate_wgsl_source("ray_emit.wgsl", ray_emit_src).unwrap();
}
