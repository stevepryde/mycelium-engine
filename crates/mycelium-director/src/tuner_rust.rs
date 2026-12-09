//! `syn::parse_file`-verified Rust `const` and `impl Default` literal span rewriting (`DIR-6`).

use serde_json::Value as Json;
use syn::{Expr, ImplItem, Item, Member, Stmt, Type, UnOp};

use crate::tuner_source::{
    find_matching_delim, format_literal, is_ident_continue, is_ident_start,
    skip_comments_and_strings, skip_ws_and_comments, skip_ws_and_comments_and_strings,
};

#[derive(Clone, Debug)]
enum RustEditTarget {
    ImplDefaultField { struct_name: String, field: String },
    ConstItem { const_name: String },
}

/// Rewrite a `const` item or `impl Default` field literal in a `.rs` file verified by `syn::parse_file`.
pub(crate) fn rewrite_rs_file(
    src: &str,
    target: &str,
    field: &str,
    new_val: &Json,
) -> Result<Option<String>, String> {
    let parsed = syn::parse_file(src).map_err(|e| format!("syn parse error: {e}"))?;
    let mut slug_map: Vec<(String, String)> = Vec::new();
    collect_struct_slugs(&parsed.items, &mut slug_map);

    let Some(edit_target) = find_rust_edit_target(&parsed.items, target, field, &slug_map) else {
        return Ok(None);
    };

    let span = match edit_target {
        RustEditTarget::ImplDefaultField { struct_name, field } => {
            locate_impl_default_field_span(src, &struct_name, &field)
        }
        RustEditTarget::ConstItem { const_name } => locate_const_value_span(src, &const_name),
    };

    let Some((val_start, val_end)) = span else {
        return Ok(None);
    };

    let old_lit = &src[val_start..val_end];
    let formatted = format_literal(old_lit, new_val, false);
    let mut out = String::with_capacity(src.len() + formatted.len());
    out.push_str(&src[..val_start]);
    out.push_str(&formatted);
    out.push_str(&src[val_end..]);
    Ok(Some(out))
}

fn collect_struct_slugs(items: &[Item], out: &mut Vec<(String, String)>) {
    for item in items {
        match item {
            Item::Struct(s) => {
                for attr in &s.attrs {
                    let is_meta_attr = attr.path().is_ident("component")
                        || attr.path().is_ident("tune_resource")
                        || attr.path().is_ident("tune");
                    if is_meta_attr {
                        let _ = attr.parse_nested_meta(|meta| {
                            if meta.path.is_ident("slug")
                                && let Ok(val) = meta.value()
                                && let Ok(lit) = val.parse::<syn::LitStr>()
                            {
                                out.push((lit.value(), s.ident.to_string()));
                            }
                            Ok(())
                        });
                    }
                }
            }
            Item::Mod(m) => {
                if let Some((_, sub)) = &m.content {
                    collect_struct_slugs(sub, out);
                }
            }
            _ => {}
        }
    }
}

fn find_rust_edit_target(
    items: &[Item],
    target: &str,
    field: &str,
    slug_map: &[(String, String)],
) -> Option<RustEditTarget> {
    for item in items {
        match item {
            Item::Impl(imp) => {
                let is_default = imp.trait_.as_ref().is_some_and(|(_, p, _)| {
                    p.segments.last().is_some_and(|s| s.ident == "Default")
                });
                if !is_default {
                    continue;
                }
                let Type::Path(tp) = imp.self_ty.as_ref() else {
                    continue;
                };
                let Some(seg) = tp.path.segments.last() else {
                    continue;
                };
                let struct_name = seg.ident.to_string();
                if !struct_matches_target(&struct_name, target, slug_map) {
                    continue;
                }
                for impl_item in &imp.items {
                    if let ImplItem::Fn(func) = impl_item
                        && func.sig.ident == "default"
                        && let Some(es) = extract_returned_struct_expr(&func.block.stmts)
                    {
                        for fv in &es.fields {
                            if let Member::Named(ident) = &fv.member
                                && ident == field
                                && is_supported_literal_expr(&fv.expr)
                            {
                                return Some(RustEditTarget::ImplDefaultField {
                                    struct_name,
                                    field: field.to_string(),
                                });
                            }
                        }
                    }
                }
            }
            Item::Const(c) => {
                if is_supported_literal_expr(&c.expr)
                    && const_matches_target_field(&c.ident.to_string(), target, field)
                {
                    return Some(RustEditTarget::ConstItem {
                        const_name: c.ident.to_string(),
                    });
                }
            }
            Item::Mod(m) => {
                if let Some((_, sub)) = &m.content
                    && let Some(found) = find_rust_edit_target(sub, target, field, slug_map)
                {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_returned_struct_expr(stmts: &[Stmt]) -> Option<&syn::ExprStruct> {
    let last = stmts.last()?;
    let Stmt::Expr(expr, _) = last else {
        return None;
    };
    unwrap_struct_expr(expr)
}

fn unwrap_struct_expr(expr: &Expr) -> Option<&syn::ExprStruct> {
    match expr {
        Expr::Struct(es) => Some(es),
        Expr::Return(r) => r.expr.as_deref().and_then(unwrap_struct_expr),
        Expr::Block(b) => extract_returned_struct_expr(&b.block.stmts),
        _ => None,
    }
}

fn is_supported_literal_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(lit) => matches!(
            lit.lit,
            syn::Lit::Bool(_) | syn::Lit::Int(_) | syn::Lit::Float(_)
        ),
        Expr::Unary(u) if matches!(u.op, UnOp::Neg(_)) => matches!(
            u.expr.as_ref(),
            Expr::Lit(lit) if matches!(lit.lit, syn::Lit::Int(_) | syn::Lit::Float(_))
        ),
        _ => false,
    }
}

fn norm_name(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

fn struct_matches_target(struct_name: &str, target: &str, slug_map: &[(String, String)]) -> bool {
    if slug_map
        .iter()
        .any(|(slug, sname)| sname == struct_name && slug == target)
    {
        return true;
    }
    norm_name(struct_name) == norm_name(target)
}

fn const_matches_target_field(const_ident: &str, target: &str, field: &str) -> bool {
    let c_norm = norm_name(const_ident);
    let f_norm = norm_name(field);
    let combined = norm_name(&format!("{target}_{field}"));
    c_norm == f_norm || c_norm == combined
}

fn locate_const_value_span(src: &str, const_name: &str) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        i = skip_ws_and_comments_and_strings(bytes, i, bytes.len(), true);
        if i >= bytes.len() {
            break;
        }
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            if &src[start..i] == "const" {
                let name_start = skip_ws_and_comments(bytes, i, bytes.len());
                if name_start < bytes.len() && is_ident_start(bytes[name_start]) {
                    let mut name_end = name_start + 1;
                    while name_end < bytes.len() && is_ident_continue(bytes[name_end]) {
                        name_end += 1;
                    }
                    if &src[name_start..name_end] == const_name {
                        let eq_pos = find_top_level_char(bytes, name_end, bytes.len(), b'=')?;
                        let val_start = skip_ws_and_comments(bytes, eq_pos + 1, bytes.len());
                        let semi_pos = find_top_level_char(bytes, val_start, bytes.len(), b';')?;
                        let val_end = trim_trailing_ws(bytes, val_start, semi_pos);
                        return (val_end > val_start).then_some((val_start, val_end));
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn locate_impl_default_field_span(
    src: &str,
    struct_name: &str,
    field: &str,
) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        i = skip_ws_and_comments_and_strings(bytes, i, bytes.len(), true);
        if i >= bytes.len() {
            break;
        }
        if is_ident_start(bytes[i]) {
            let kw_start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            if &src[kw_start..i] == "impl" {
                let brace_pos = find_top_level_char(bytes, i, bytes.len(), b'{')?;
                let header = &src[i..brace_pos];
                let impl_end = find_matching_delim(bytes, brace_pos, bytes.len(), true)?;
                if header.contains("Default")
                    && header_mentions_ident(header, struct_name)
                    && let Some(span) =
                        find_default_fn_field_span(src, brace_pos + 1, impl_end, struct_name, field)
                {
                    return Some(span);
                }
                i = impl_end + 1;
            }
        } else {
            i += 1;
        }
    }
    None
}

fn header_mentions_ident(header: &str, ident: &str) -> bool {
    let bytes = header.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            if &header[start..i] == ident {
                return true;
            }
        } else {
            i += 1;
        }
    }
    false
}

fn find_default_fn_field_span(
    src: &str,
    start: usize,
    end: usize,
    struct_name: &str,
    field: &str,
) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    let mut i = start;
    while i < end {
        i = skip_ws_and_comments_and_strings(bytes, i, end, true);
        if i >= end {
            break;
        }
        if is_ident_start(bytes[i]) {
            let kw_start = i;
            i += 1;
            while i < end && is_ident_continue(bytes[i]) {
                i += 1;
            }
            if &src[kw_start..i] == "fn" {
                let name_start = skip_ws_and_comments(bytes, i, end);
                if name_start < end && is_ident_start(bytes[name_start]) {
                    let mut name_end = name_start + 1;
                    while name_end < end && is_ident_continue(bytes[name_end]) {
                        name_end += 1;
                    }
                    if &src[name_start..name_end] == "default" {
                        let fn_brace = find_top_level_char(bytes, name_end, end, b'{')?;
                        let fn_end = find_matching_delim(bytes, fn_brace, end, true)?;
                        return find_struct_literal_field_span(
                            src,
                            fn_brace + 1,
                            fn_end,
                            struct_name,
                            field,
                        );
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn find_struct_literal_field_span(
    src: &str,
    start: usize,
    end: usize,
    struct_name: &str,
    field: &str,
) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    let mut i = start;
    while i < end {
        i = skip_ws_and_comments_and_strings(bytes, i, end, true);
        if i >= end {
            break;
        }
        if is_ident_start(bytes[i]) {
            let ident_start = i;
            i += 1;
            while i < end && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let ident = &src[ident_start..i];
            if ident == "Self" || ident == struct_name {
                let after = skip_ws_and_comments(bytes, i, end);
                if after < end && bytes[after] == b'{' {
                    let lit_end = find_matching_delim(bytes, after, end, true)?;
                    if let Some(span) = scan_struct_fields_for(src, after + 1, lit_end, field) {
                        return Some(span);
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn scan_struct_fields_for(
    src: &str,
    start: usize,
    end: usize,
    field: &str,
) -> Option<(usize, usize)> {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut depth = 0usize;
    while i < end {
        i = skip_ws_and_comments_and_strings(bytes, i, end, true);
        if i >= end {
            break;
        }
        match bytes[i] {
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b if depth == 0 && is_ident_start(b) => {
                let ident_start = i;
                i += 1;
                while i < end && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                if &src[ident_start..i] == field {
                    let after = skip_ws_and_comments(bytes, i, end);
                    if after < end && bytes[after] == b':' && bytes.get(after + 1) != Some(&b':') {
                        let val_start = skip_ws_and_comments(bytes, after + 1, end);
                        let comma_or_end = find_field_terminator(bytes, val_start, end);
                        let val_end = trim_trailing_ws(bytes, val_start, comma_or_end);
                        if val_end > val_start {
                            return Some((val_start, val_end));
                        }
                    }
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn find_field_terminator(bytes: &[u8], start: usize, end: usize) -> usize {
    let mut i = start;
    let mut depth = 0usize;
    while i < end {
        i = skip_comments_and_strings(bytes, i, end, true);
        if i >= end {
            break;
        }
        match bytes[i] {
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                if depth == 0 {
                    return i;
                }
                depth -= 1;
                i += 1;
            }
            b',' if depth == 0 => return i,
            _ => i += 1,
        }
    }
    end
}

fn find_top_level_char(bytes: &[u8], start: usize, end: usize, target: u8) -> Option<usize> {
    let mut i = start;
    let mut depth = 0usize;
    while i < end {
        i = skip_comments_and_strings(bytes, i, end, true);
        if i >= end {
            break;
        }
        let b = bytes[i];
        if depth == 0 && b == target {
            return Some(i);
        }
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    None
}

fn trim_trailing_ws(bytes: &[u8], start: usize, end: usize) -> usize {
    let mut cur = end;
    while cur > start && bytes[cur - 1].is_ascii_whitespace() {
        cur -= 1;
    }
    cur
}
