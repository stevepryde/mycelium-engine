//! WGSL tokenizer, delimiter checker, and constant-integer expression helpers (`PROJ-2`, `REN-9`).

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TokKind {
    Word(String),
    Op(String),
    Mark(char),
}

#[derive(Clone, Debug)]
pub(crate) struct Tok {
    pub kind: TokKind,
    pub line: u32,
    pub col: u32,
}

impl Tok {
    pub fn is_word(&self, s: &str) -> bool {
        matches!(&self.kind, TokKind::Word(w) if w == s)
    }
    pub fn is_mark(&self, c: char) -> bool {
        matches!(self.kind, TokKind::Mark(m) if m == c)
    }
    pub fn is_op(&self, s: &str) -> bool {
        matches!(&self.kind, TokKind::Op(o) if o == s)
    }
    pub fn as_word(&self) -> Option<&str> {
        match &self.kind {
            TokKind::Word(w) => Some(w.as_str()),
            _ => None,
        }
    }
}

pub(crate) fn tokenize(label: &str, src: &str) -> Result<Vec<Tok>, String> {
    let mut toks = Vec::new();
    let mut chars = src.char_indices().peekable();
    let (mut line, mut col) = (1u32, 1u32);

    while let Some((_, c)) = chars.next() {
        let (tl, tc) = (line, col);
        if c == '\n' {
            line += 1;
            col = 1;
        } else if c.is_whitespace() {
            col += 1;
        } else if c == '/' && chars.peek().is_some_and(|&(_, n)| n == '/') {
            chars.next();
            col += 2;
            for (_, nc) in chars.by_ref() {
                if nc == '\n' {
                    line += 1;
                    col = 1;
                    break;
                }
                col += 1;
            }
        } else if c == '/' && chars.peek().is_some_and(|&(_, n)| n == '*') {
            chars.next();
            col += 2;
            let (mut depth, mut prev) = (1usize, ' ');
            for (_, nc) in chars.by_ref() {
                if nc == '\n' {
                    line += 1;
                    col = 1;
                    prev = ' ';
                    continue;
                }
                col += 1;
                match (prev, nc) {
                    ('/', '*') => {
                        depth += 1;
                        prev = ' ';
                    }
                    ('*', '/') => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                        prev = ' ';
                    }
                    _ => prev = nc,
                }
            }
            if depth > 0 {
                return Err(format!("{label}:{tl}:{tc}: unterminated block comment"));
            }
        } else if c.is_ascii_alphanumeric() || c == '_' {
            let mut word = String::from(c);
            col += 1;
            while let Some(&(_, nc)) = chars.peek() {
                let digits_only = !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit());
                if nc.is_ascii_alphanumeric() || nc == '_' || (nc == '.' && digits_only) {
                    word.push(nc);
                    chars.next();
                    col += 1;
                } else {
                    break;
                }
            }
            toks.push(Tok {
                kind: TokKind::Word(word),
                line: tl,
                col: tc,
            });
        } else {
            let two = match (c, chars.peek().map(|&(_, n)| n)) {
                ('<', Some('=')) => Some("<="),
                ('>', Some('=')) => Some(">="),
                ('=', Some('=')) => Some("=="),
                ('!', Some('=')) => Some("!="),
                ('+', Some('+')) => Some("++"),
                ('-', Some('-')) => Some("--"),
                ('+', Some('=')) => Some("+="),
                ('-', Some('=')) => Some("-="),
                ('-', Some('>')) => Some("->"),
                ('&', Some('&')) => Some("&&"),
                ('|', Some('|')) => Some("||"),
                _ => None,
            };
            if let Some(op) = two {
                chars.next();
                col += 2;
                toks.push(Tok {
                    kind: TokKind::Op(op.to_string()),
                    line: tl,
                    col: tc,
                });
            } else {
                col += 1;
                toks.push(Tok {
                    kind: TokKind::Mark(c),
                    line: tl,
                    col: tc,
                });
            }
        }
    }
    Ok(toks)
}

pub(crate) fn check_balanced_delimiters(label: &str, toks: &[Tok]) -> Result<(), String> {
    let mut stack: Vec<(char, u32, u32)> = Vec::new();
    for tok in toks {
        let TokKind::Mark(c) = tok.kind else {
            continue;
        };
        match c {
            '{' | '(' | '[' => stack.push((c, tok.line, tok.col)),
            '}' | ')' | ']' => {
                let want = match c {
                    '}' => '{',
                    ')' => '(',
                    _ => '[',
                };
                match stack.pop() {
                    Some((open, _, _)) if open == want => {}
                    Some((open, ol, oc)) => {
                        return Err(format!(
                            "{label}:{}:{}: mismatched `{c}` (opened `{open}` at {ol}:{oc})",
                            tok.line, tok.col
                        ));
                    }
                    None => {
                        return Err(format!(
                            "{label}:{}:{}: unexpected closing `{c}`",
                            tok.line, tok.col
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    if let Some((open, line, col)) = stack.pop() {
        return Err(format!("{label}:{line}:{col}: unclosed `{open}`"));
    }
    Ok(())
}

pub(crate) fn eval_const_int(expr: &[Tok], consts: &BTreeMap<String, i64>) -> Option<i64> {
    if expr.is_empty() {
        return None;
    }
    if expr.len() == 2 && expr[0].is_mark('-') {
        return eval_const_int(&expr[1..], consts).map(|v| -v);
    }
    if expr.len() == 1
        && let Some(word) = expr[0].as_word()
    {
        return consts.get(word).copied().or_else(|| {
            let trimmed = word.trim_end_matches(['u', 'i']);
            trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
                .map_or_else(
                    || trimmed.parse::<i64>().ok(),
                    |hex| i64::from_str_radix(hex, 16).ok(),
                )
        });
    }
    if expr.len() == 4
        && matches!(expr[0].as_word(), Some("u32" | "i32"))
        && expr[1].is_mark('(')
        && expr[3].is_mark(')')
    {
        return eval_const_int(&expr[2..3], consts);
    }
    None
}

pub(crate) fn find_top_semicolon(toks: &[Tok], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, tok) in toks.iter().enumerate().skip(start) {
        if tok.is_mark('(') || tok.is_mark('{') || tok.is_mark('[') {
            depth += 1;
        } else if tok.is_mark(')') || tok.is_mark('}') || tok.is_mark(']') {
            depth = depth.saturating_sub(1);
        } else if depth == 0 && tok.is_mark(';') {
            return Some(i);
        }
    }
    None
}

pub(crate) fn skip_delim(toks: &[Tok], open_idx: usize, open: char, close: char) -> usize {
    let mut depth = 0usize;
    for (idx, tok) in toks.iter().enumerate().skip(open_idx) {
        if tok.is_mark(open) {
            depth += 1;
        } else if tok.is_mark(close) {
            depth -= 1;
            if depth == 0 {
                return idx;
            }
        }
    }
    toks.len().saturating_sub(1)
}

pub(crate) fn parse_counted_for(
    label: &str,
    fn_name: &str,
    header: &[Tok],
    line: u32,
    col: u32,
    consts: &BTreeMap<String, i64>,
    loop_budget: u64,
) -> Result<u64, String> {
    let mut semis = Vec::new();
    let mut depth = 0usize;
    for (idx, tok) in header.iter().enumerate() {
        if tok.is_mark('(') {
            depth += 1;
        } else if tok.is_mark(')') {
            depth = depth.saturating_sub(1);
        } else if depth == 0 && tok.is_mark(';') {
            semis.push(idx);
        }
    }
    if semis.len() != 2 {
        return Err(format!(
            "{label}:{line}:{col}: `for` loop in `{fn_name}` is not a counted loop (violates SHADER_LOOP_BUDGET {loop_budget})"
        ));
    }
    let (init, cond, update) = (
        &header[..semis[0]],
        &header[semis[0] + 1..semis[1]],
        &header[semis[1] + 1..],
    );
    let (counter, start) = parse_for_init(init, consts).ok_or_else(|| {
        format!("{label}:{line}:{col}: `for` loop in `{fn_name}` has non-constant initializer (UnboundedLoop)")
    })?;
    let (inclusive, limit) = parse_for_cond(cond, &counter, consts).ok_or_else(|| {
        format!(
            "{label}:{line}:{col}: `for` loop in `{fn_name}` has non-constant bound (UnboundedLoop)"
        )
    })?;
    let step = parse_for_step(update, &counter, consts).ok_or_else(|| {
        format!("{label}:{line}:{col}: `for` loop in `{fn_name}` has non-constant or non-positive step (UnboundedLoop)")
    })?;
    if inclusive && limit >= i64::from(u32::MAX) {
        return Err(format!(
            "{label}:{line}:{col}: `for` loop in `{fn_name}` counter overflows at limit {limit} (UnboundedLoop)"
        ));
    }
    if start > limit || (start == limit && !inclusive) {
        return Ok(0);
    }
    let (span, step_u) = ((limit - start) as u64, step as u64);
    Ok(if inclusive {
        span / step_u + 1
    } else {
        span.div_ceil(step_u)
    })
}

fn parse_for_init(init: &[Tok], consts: &BTreeMap<String, i64>) -> Option<(String, i64)> {
    let idx = usize::from(init.first().is_some_and(|t| t.is_word("var")));
    let name = init.get(idx)?.as_word()?.to_string();
    let eq = init.iter().position(|t| t.is_mark('='))?;
    Some((name, eval_const_int(&init[eq + 1..], consts)?))
}

fn parse_for_cond(
    cond: &[Tok],
    counter: &str,
    consts: &BTreeMap<String, i64>,
) -> Option<(bool, i64)> {
    if cond.len() < 3 {
        return None;
    }
    if cond[0].is_word(counter) {
        let inc = if cond[1].is_mark('<') {
            false
        } else if cond[1].is_op("<=") {
            true
        } else {
            return None;
        };
        return Some((inc, eval_const_int(&cond[2..], consts)?));
    }
    let op_idx = cond.iter().position(|t| t.is_mark('>') || t.is_op(">="))?;
    if cond[op_idx + 1..].len() == 1 && cond[op_idx + 1].is_word(counter) {
        return Some((
            cond[op_idx].is_op(">="),
            eval_const_int(&cond[..op_idx], consts)?,
        ));
    }
    None
}

fn parse_for_step(update: &[Tok], counter: &str, consts: &BTreeMap<String, i64>) -> Option<i64> {
    if update.len() == 2
        && ((update[0].is_word(counter) && update[1].is_op("++"))
            || (update[0].is_op("++") && update[1].is_word(counter)))
    {
        return Some(1);
    }
    if update.len() >= 3 && update[0].is_word(counter) && update[1].is_op("+=") {
        let step = eval_const_int(&update[2..], consts)?;
        return (step > 0).then_some(step);
    }
    if update.len() >= 5
        && update[0].is_word(counter)
        && update[1].is_mark('=')
        && update[2].is_word(counter)
        && update[3].is_mark('+')
    {
        let step = eval_const_int(&update[4..], consts)?;
        return (step > 0).then_some(step);
    }
    None
}
