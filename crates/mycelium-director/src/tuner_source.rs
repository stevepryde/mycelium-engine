//! Disk source persistence for `#[tune]` fields: `.ron` tuning/prefab files
//! and dispatch to `tuner_rust` for `const` / `impl Default` Rust source spans (`DIR-6`).

use std::path::{Path, PathBuf};

use serde_json::Value as Json;

use crate::tuner_rust::rewrite_rs_file;

/// Commit one dirty `(target, field, value)` to an owning `.ron` file or `.rs` source file.
pub(crate) fn commit_single_field(
    project_root: &Path,
    target: &str,
    field: &str,
    value: &Json,
    is_entity_component: bool,
) -> Result<String, String> {
    // 1. Check existing `world/tuning/<target>.ron` containing `<field>: ...`.
    let tuning_path = project_root
        .join("world")
        .join("tuning")
        .join(format!("{target}.ron"));
    if tuning_path.is_file() {
        let src = std::fs::read_to_string(&tuning_path)
            .map_err(|e| format!("reading {}: {e}", tuning_path.display()))?;
        if let Some(updated) = rewrite_ron_field(&src, None, field, value) {
            std::fs::write(&tuning_path, updated)
                .map_err(|e| format!("writing {}: {e}", tuning_path.display()))?;
            return Ok(tuning_path.display().to_string());
        }
    }

    // 2. Check existing `world/prefabs/*.prefab.ron` if this is a component or matches target.
    let prefabs_dir = project_root.join("world").join("prefabs");
    if prefabs_dir.is_dir() {
        let mut prefab_files = Vec::new();
        collect_files_with_suffix(&prefabs_dir, ".prefab.ron", &mut prefab_files)?;
        for path in prefab_files {
            let src = std::fs::read_to_string(&path)
                .map_err(|e| format!("reading {}: {e}", path.display()))?;
            let scope = if is_entity_component {
                Some(target)
            } else {
                None
            };
            if let Some(updated) = rewrite_ron_field(&src, scope, field, value) {
                std::fs::write(&path, updated)
                    .map_err(|e| format!("writing {}: {e}", path.display()))?;
                return Ok(path.display().to_string());
            }
        }
    }

    // 3. Scan `crates/game-logic/src/**/*.rs` via `syn::parse_file` for `impl Default` or `const`.
    let game_logic_src = project_root.join("crates").join("game-logic").join("src");
    if game_logic_src.is_dir() {
        let mut rs_files = Vec::new();
        collect_files_with_suffix(&game_logic_src, ".rs", &mut rs_files)?;
        for path in rs_files {
            let src = std::fs::read_to_string(&path)
                .map_err(|e| format!("reading {}: {e}", path.display()))?;
            if let Some(updated) = rewrite_rs_file(&src, target, field, value)? {
                std::fs::write(&path, updated)
                    .map_err(|e| format!("writing {}: {e}", path.display()))?;
                return Ok(path.display().to_string());
            }
        }
    }

    // 4. Fallback: create or append into `world/tuning/<target>.ron`.
    let tuning_dir = project_root.join("world").join("tuning");
    std::fs::create_dir_all(&tuning_dir)
        .map_err(|e| format!("creating {}: {e}", tuning_dir.display()))?;
    let formatted_val = format_literal("", value, true);
    let updated = if tuning_path.is_file() {
        let existing = std::fs::read_to_string(&tuning_path)
            .map_err(|e| format!("reading {}: {e}", tuning_path.display()))?;
        insert_ron_field(&existing, field, &formatted_val)
    } else {
        format!("(\n    {field}: {formatted_val},\n)\n")
    };
    std::fs::write(&tuning_path, updated)
        .map_err(|e| format!("writing {}: {e}", tuning_path.display()))?;
    Ok(tuning_path.display().to_string())
}

fn collect_files_with_suffix(
    dir: &Path,
    suffix: &str,
    out: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("reading {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading entry in {}: {e}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_files_with_suffix(&path, suffix, out)?;
        } else if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(suffix))
        {
            out.push(path);
        }
    }
    out.sort();
    Ok(())
}

fn insert_ron_field(existing: &str, field: &str, formatted_val: &str) -> String {
    if let Some(close_idx) = existing.rfind(')') {
        let before = existing[..close_idx].trim_end();
        let needs_comma = !before.ends_with('(') && !before.ends_with(',');
        let comma = if needs_comma { "," } else { "" };
        format!(
            "{before}{comma}\n    {field}: {formatted_val},\n{}",
            &existing[close_idx..]
        )
    } else {
        format!("(\n    {field}: {formatted_val},\n)\n")
    }
}

/// Rewrite `<field>: <literal>` inside a `.ron` file, optionally scoped under `scope_target`.
pub(crate) fn rewrite_ron_field(
    src: &str,
    scope_target: Option<&str>,
    field: &str,
    new_val: &Json,
) -> Option<String> {
    let (range_start, range_end) = match scope_target {
        Some(target) => find_ron_scope(src, target)?,
        None => (0, src.len()),
    };

    let bytes = src.as_bytes();
    let mut i = range_start;
    while i < range_end {
        i = skip_ws_and_comments_and_strings(bytes, i, range_end, false);
        if i >= range_end {
            break;
        }
        if is_ident_start(bytes[i]) {
            let ident_start = i;
            i += 1;
            while i < range_end && is_ident_continue(bytes[i]) {
                i += 1;
            }
            if &src[ident_start..i] == field {
                let after_ident = skip_ws_and_comments(bytes, i, range_end);
                if after_ident < range_end
                    && bytes[after_ident] == b':'
                    && bytes.get(after_ident + 1) != Some(&b':')
                {
                    let val_start = skip_ws_and_comments(bytes, after_ident + 1, range_end);
                    if val_start < range_end {
                        let val_end = scan_ron_value_end(bytes, val_start, range_end);
                        if val_end > val_start {
                            let old_lit = &src[val_start..val_end];
                            let formatted = format_literal(old_lit, new_val, true);
                            let mut out = String::with_capacity(src.len() + formatted.len());
                            out.push_str(&src[..val_start]);
                            out.push_str(&formatted);
                            out.push_str(&src[val_end..]);
                            return Some(out);
                        }
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn find_ron_scope(src: &str, target: &str) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        i = skip_ws_and_comments_and_strings(bytes, i, bytes.len(), false);
        if i >= bytes.len() {
            break;
        }
        let next_pos = if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            (&src[start..i] == target).then_some(i)
        } else if bytes[i] == b'"' {
            let str_start = i + 1;
            let str_end = scan_string_end(bytes, i, bytes.len());
            let matched = str_end > str_start && &src[str_start..str_end - 1] == target;
            i = str_end;
            matched.then_some(str_end)
        } else {
            i += 1;
            None
        };

        if let Some(pos) = next_pos {
            let after = skip_ws_and_comments(bytes, pos, bytes.len());
            if after < bytes.len() && bytes[after] == b':' {
                let open = skip_ws_and_comments(bytes, after + 1, bytes.len());
                if open < bytes.len() && (bytes[open] == b'(' || bytes[open] == b'{') {
                    let close = find_matching_delim(bytes, open, bytes.len(), false)?;
                    return Some((open + 1, close));
                }
            }
        }
    }
    None
}

fn scan_ron_value_end(bytes: &[u8], start: usize, end: usize) -> usize {
    if start >= end {
        return start;
    }
    if (bytes[start] == b'(' || bytes[start] == b'[' || bytes[start] == b'{')
        && let Some(close) = find_matching_delim(bytes, start, end, false)
    {
        return close + 1;
    }
    let mut i = start;
    while i < end {
        match bytes[i] {
            b',' | b')' | b']' | b'}' | b'\n' | b'\r' | b' ' | b'\t' => break,
            b'/' if bytes.get(i + 1) == Some(&b'/') || bytes.get(i + 1) == Some(&b'*') => break,
            _ => i += 1,
        }
    }
    i
}

pub(crate) fn format_literal(old_lit: &str, new_val: &Json, ron_mode: bool) -> String {
    match new_val {
        Json::Bool(b) => b.to_string(),
        Json::Number(n) => {
            let trimmed = old_lit.trim();
            let suffix = extract_numeric_suffix(trimmed);
            let is_float_lit = trimmed.contains('.')
                || trimmed.contains('e')
                || trimmed.contains('E')
                || suffix.contains('f');

            if !is_float_lit && let Some(i) = n.as_i64() {
                return format!("{i}{suffix}");
            }
            if !is_float_lit && let Some(u) = n.as_u64() {
                return format!("{u}{suffix}");
            }
            if let Some(f) = n.as_f64() {
                let mut s = if f == 0.0 {
                    "0.0".to_string()
                } else {
                    f.to_string()
                };
                if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                    s.push_str(".0");
                }
                return format!("{s}{suffix}");
            }
            n.to_string()
        }
        Json::Array(arr) => {
            let (open, close) = if ron_mode && !old_lit.trim_start().starts_with('[') {
                ("(", ")")
            } else {
                ("[", "]")
            };
            let parts: Vec<String> = arr
                .iter()
                .map(|elem| format_literal("0.0", elem, ron_mode))
                .collect();
            format!("{open}{}{close}", parts.join(", "))
        }
        Json::String(s) => serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\"")),
        other => other.to_string(),
    }
}

fn extract_numeric_suffix(lit: &str) -> &str {
    const SUFFIXES: &[&str] = &[
        "_f32", "_f64", "_i8", "_i16", "_i32", "_i64", "_isize", "_u8", "_u16", "_u32", "_u64",
        "_usize", "f32", "f64", "i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64",
        "usize",
    ];
    SUFFIXES
        .iter()
        .copied()
        .find(|s| lit.ends_with(s))
        .unwrap_or("")
}

pub(crate) fn find_matching_delim(
    bytes: &[u8],
    open: usize,
    end: usize,
    rust_mode: bool,
) -> Option<usize> {
    let (open_ch, close_ch) = match bytes.get(open).copied()? {
        b'(' => (b'(', b')'),
        b'[' => (b'[', b']'),
        b'{' => (b'{', b'}'),
        _ => return None,
    };
    let mut depth = 1usize;
    let mut i = open + 1;
    while i < end {
        i = skip_comments_and_strings(bytes, i, end, rust_mode);
        if i >= end {
            break;
        }
        if bytes[i] == open_ch {
            depth += 1;
        } else if bytes[i] == close_ch {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

pub(crate) fn skip_ws_and_comments_and_strings(
    bytes: &[u8],
    mut i: usize,
    end: usize,
    rust_mode: bool,
) -> usize {
    loop {
        let before = i;
        i = skip_ws_and_comments(bytes, i, end);
        i = skip_comments_and_strings(bytes, i, end, rust_mode);
        if i == before || i >= end {
            return i;
        }
    }
}

pub(crate) fn skip_ws_and_comments(bytes: &[u8], mut i: usize, end: usize) -> usize {
    while i < end {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < end && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_block_comment(bytes, i + 2, end);
        } else {
            break;
        }
    }
    i
}

pub(crate) fn skip_comments_and_strings(
    bytes: &[u8],
    mut i: usize,
    end: usize,
    rust_mode: bool,
) -> usize {
    while i < end {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < end && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_block_comment(bytes, i + 2, end);
        } else if bytes[i] == b'"' {
            i = scan_string_end(bytes, i, end);
        } else if rust_mode && bytes[i] == b'\'' {
            if let Some(next) = scan_char_literal_end(bytes, i, end) {
                i = next;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize, end: usize) -> usize {
    let mut depth = 1usize;
    while i < end && depth > 0 {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    i
}

fn scan_string_end(bytes: &[u8], quote_pos: usize, end: usize) -> usize {
    let mut i = quote_pos + 1;
    while i < end {
        if bytes[i] == b'\\' {
            i = (i + 2).min(end);
        } else if bytes[i] == b'"' {
            return i + 1;
        } else {
            i += 1;
        }
    }
    end
}

fn scan_char_literal_end(bytes: &[u8], quote_pos: usize, end: usize) -> Option<usize> {
    let mut i = quote_pos + 1;
    if i >= end {
        return None;
    }
    if bytes[i] == b'\\' {
        i += 1;
        while i < end && bytes[i] != b'\'' {
            i += 1;
        }
        return (i < end).then_some(i + 1);
    }
    let ch_len = if bytes[i] < 0x80 {
        1
    } else if bytes[i] < 0xE0 {
        2
    } else if bytes[i] < 0xF0 {
        3
    } else {
        4
    };
    (i + ch_len < end && bytes[i + ch_len] == b'\'').then_some(i + ch_len + 1)
}

pub(crate) const fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

pub(crate) const fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
