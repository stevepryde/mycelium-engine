//! A RON reader that keeps the line of every value.
//!
//! Content is validated against declarations that are themselves content
//! (a prefab against its component declarations), so a type error has to be
//! reported at the line of the offending value long after parsing. This
//! reader therefore produces a tree of [`Node`]s that each carry their line.
//!
//! Supported: booleans, integers (decimal, `0x`, `0b`, `0o`, `_`
//! separators), floats, strings (escapes and raw strings), lists `[..]`,
//! maps `{k: v}`, tuples `(a, b)`, structs `(a: 1)`, an optional name before
//! either (`Name(..)`), bare identifiers, `//` and nested `/* */` comments
//! and trailing commas. Not supported: char and byte literals and `#![..]`
//! extension attributes.

use std::fmt;

/// Deepest nesting of lists, maps, tuples and structs.
const MAX_DEPTH: u32 = 64;

/// A parse or shape error at a line of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub line: u32,
    pub message: String,
}

impl Error {
    pub fn new(line: u32, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// One value and the line it starts on.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub line: u32,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    /// A bare identifier such as `Int` or `None`.
    Ident(String),
    List(Vec<Node>),
    Map(Vec<(Node, Node)>),
    /// `(a, b)` or `Name(a, b)`.
    Tuple(Option<String>, Vec<Node>),
    /// `(a: 1)`, `Name(a: 1)` or the empty `()`.
    Struct(Option<String>, Vec<Field>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    pub line: u32,
    pub value: Node,
}

impl Node {
    /// What this value is, for "expected X, found Y" messages.
    pub fn describe(&self) -> &'static str {
        match &self.kind {
            Kind::Bool(_) => "a boolean",
            Kind::Int(_) => "an integer",
            Kind::Float(_) => "a float",
            Kind::Str(_) => "a string",
            Kind::Ident(_) => "an identifier",
            Kind::List(_) => "a list",
            Kind::Map(_) => "a map",
            Kind::Tuple(..) => "a tuple",
            Kind::Struct(..) => "a struct",
        }
    }

    pub fn error(&self, message: impl Into<String>) -> Error {
        Error::new(self.line, message)
    }

    fn expected(&self, what: &str) -> Error {
        self.error(format!("expected {what}, found {}", self.describe()))
    }

    pub fn as_str(&self) -> Result<&str, Error> {
        match &self.kind {
            Kind::Str(text) => Ok(text),
            _ => Err(self.expected("a string")),
        }
    }

    pub fn as_bool(&self) -> Result<bool, Error> {
        match &self.kind {
            Kind::Bool(value) => Ok(*value),
            _ => Err(self.expected("`true` or `false`")),
        }
    }

    pub fn as_int(&self) -> Result<i64, Error> {
        match &self.kind {
            Kind::Int(value) => Ok(*value),
            _ => Err(self.expected("an integer")),
        }
    }

    pub fn as_list(&self) -> Result<&[Node], Error> {
        match &self.kind {
            Kind::List(items) => Ok(items),
            _ => Err(self.expected("a list `[..]`")),
        }
    }

    /// The fields of an unnamed struct, rejecting duplicates and any field
    /// not in `allowed`.
    pub fn as_struct(&self, allowed: &[&str]) -> Result<Struct<'_>, Error> {
        let fields = self.as_fields()?;
        for field in fields {
            if !allowed.contains(&field.name.as_str()) {
                return Err(Error::new(
                    field.line,
                    format!(
                        "unknown field `{}`; expected one of: {}",
                        field.name,
                        allowed.join(", ")
                    ),
                ));
            }
        }
        Ok(Struct { fields })
    }

    /// The fields of an unnamed struct with any field names, rejecting
    /// duplicates.
    pub fn as_fields(&self) -> Result<&[Field], Error> {
        let Kind::Struct(None, fields) = &self.kind else {
            return Err(self.expected("a struct `(name: value, ..)`"));
        };
        for (index, field) in fields.iter().enumerate() {
            if fields[..index]
                .iter()
                .any(|earlier| earlier.name == field.name)
            {
                return Err(Error::new(
                    field.line,
                    format!("field `{}` is given twice", field.name),
                ));
            }
        }
        Ok(fields)
    }
}

/// A struct whose field names have been checked.
pub struct Struct<'a> {
    fields: &'a [Field],
}

impl<'a> Struct<'a> {
    pub fn get(&self, name: &str) -> Option<&'a Node> {
        self.fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| &field.value)
    }
}

/// Parse one RON document.
pub fn parse(text: &str) -> Result<Node, Error> {
    let mut parser = Parser {
        text,
        pos: 0,
        line: 1,
    };
    parser.skip_trivia()?;
    if parser.rest().starts_with("#!") {
        return Err(parser.error("extension attributes (`#![..]`) are not supported"));
    }
    let node = parser.value(0)?;
    parser.skip_trivia()?;
    if parser.pos < text.len() {
        return Err(parser.error("unexpected text after the value"));
    }
    Ok(node)
}

struct Parser<'a> {
    text: &'a str,
    pos: usize,
    line: u32,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
        }
        Some(ch)
    }

    fn eat(&mut self, ch: char) -> bool {
        if self.peek() == Some(ch) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn error(&self, message: impl Into<String>) -> Error {
        Error::new(self.line, message)
    }

    fn skip_trivia(&mut self) -> Result<(), Error> {
        loop {
            let rest = self.rest();
            if rest.starts_with("//") {
                while !matches!(self.peek(), None | Some('\n')) {
                    self.bump();
                }
            } else if rest.starts_with("/*") {
                let start = self.line;
                let mut depth = 0u32;
                loop {
                    let rest = self.rest();
                    if rest.starts_with("/*") {
                        depth += 1;
                        self.pos += 2;
                    } else if rest.starts_with("*/") {
                        depth -= 1;
                        self.pos += 2;
                        if depth == 0 {
                            break;
                        }
                    } else if self.bump().is_none() {
                        return Err(Error::new(start, "this block comment is never closed"));
                    }
                }
            } else if self.peek().is_some_and(char::is_whitespace) {
                self.bump();
            } else {
                return Ok(());
            }
        }
    }

    fn value(&mut self, depth: u32) -> Result<Node, Error> {
        if depth > MAX_DEPTH {
            return Err(self.error(format!("values are nested deeper than {MAX_DEPTH} levels")));
        }
        let line = self.line;
        let kind = match self.peek() {
            None => return Err(self.error("expected a value, found the end of the file")),
            Some('[') => {
                self.bump();
                Kind::List(self.sequence(']', depth)?)
            }
            Some('{') => {
                self.bump();
                self.map(depth)?
            }
            Some('(') => {
                self.bump();
                self.parens(None, depth)?
            }
            Some('"') => {
                self.bump();
                Kind::Str(self.string()?)
            }
            Some('\'') => return Err(self.error("char literals are not supported; use a string")),
            Some(ch) if ch.is_ascii_digit() || matches!(ch, '+' | '-' | '.') => self.number()?,
            Some(ch) if ch.is_ascii_alphabetic() || ch == '_' => {
                if let Some(raw) = self.raw_string()? {
                    Kind::Str(raw)
                } else {
                    let ident = self.ident();
                    self.skip_trivia()?;
                    if self.eat('(') {
                        self.parens(Some(ident), depth)?
                    } else {
                        match ident.as_str() {
                            "true" => Kind::Bool(true),
                            "false" => Kind::Bool(false),
                            _ => Kind::Ident(ident),
                        }
                    }
                }
            }
            Some(ch) => return Err(self.error(format!("unexpected `{ch}`"))),
        };
        Ok(Node { line, kind })
    }

    fn ident(&mut self) -> String {
        let start = self.pos;
        while self
            .peek()
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            self.bump();
        }
        self.text[start..self.pos].to_string()
    }

    /// Items up to `close`, comma separated, with an optional trailing comma.
    fn sequence(&mut self, close: char, depth: u32) -> Result<Vec<Node>, Error> {
        let mut items = Vec::new();
        loop {
            self.skip_trivia()?;
            if self.eat(close) {
                return Ok(items);
            }
            items.push(self.value(depth + 1)?);
            self.separator(close)?;
        }
    }

    /// After an item: a comma, or the closing delimiter next.
    fn separator(&mut self, close: char) -> Result<(), Error> {
        self.skip_trivia()?;
        if self.eat(',') || self.peek() == Some(close) {
            Ok(())
        } else {
            Err(self.error(format!("expected `,` or `{close}`")))
        }
    }

    fn map(&mut self, depth: u32) -> Result<Kind, Error> {
        let mut entries = Vec::new();
        loop {
            self.skip_trivia()?;
            if self.eat('}') {
                return Ok(Kind::Map(entries));
            }
            let key = self.value(depth + 1)?;
            self.skip_trivia()?;
            if !self.eat(':') {
                return Err(self.error("expected `:` after the map key"));
            }
            self.skip_trivia()?;
            let value = self.value(depth + 1)?;
            entries.push((key, value));
            self.separator('}')?;
        }
    }

    /// The inside of `( .. )`: a struct when the first item is `name:`,
    /// otherwise a tuple.
    fn parens(&mut self, name: Option<String>, depth: u32) -> Result<Kind, Error> {
        self.skip_trivia()?;
        if self.eat(')') {
            return Ok(Kind::Struct(name, Vec::new()));
        }
        if !self.at_field_name() {
            return Ok(Kind::Tuple(name, self.sequence(')', depth)?));
        }
        let mut fields = Vec::new();
        loop {
            self.skip_trivia()?;
            if self.eat(')') {
                return Ok(Kind::Struct(name, fields));
            }
            let line = self.line;
            if !self.at_field_name() {
                return Err(self.error("expected a field `name: value`"));
            }
            let field = self.ident();
            self.skip_trivia()?;
            self.eat(':');
            self.skip_trivia()?;
            let value = self.value(depth + 1)?;
            fields.push(Field {
                name: field,
                line,
                value,
            });
            self.separator(')')?;
        }
    }

    /// Whether an identifier followed by `:` starts here.
    fn at_field_name(&self) -> bool {
        let rest = self.rest();
        let end = rest
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .unwrap_or(rest.len());
        end > 0
            && !rest.starts_with(|ch: char| ch.is_ascii_digit())
            && rest[end..].trim_start().starts_with(':')
    }

    fn string(&mut self) -> Result<String, Error> {
        let start = self.line;
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err(Error::new(start, "this string is never closed")),
                Some('"') => return Ok(out),
                Some('\\') => out.push(self.escape()?),
                Some(ch) => out.push(ch),
            }
        }
    }

    fn escape(&mut self) -> Result<char, Error> {
        match self.bump() {
            Some('n') => Ok('\n'),
            Some('r') => Ok('\r'),
            Some('t') => Ok('\t'),
            Some('0') => Ok('\0'),
            Some('\\') => Ok('\\'),
            Some('"') => Ok('"'),
            Some('\'') => Ok('\''),
            Some('x') => {
                let digits = self.take_while(|ch| ch.is_ascii_hexdigit(), 2);
                self.code_point(digits)
            }
            Some('u') => {
                if !self.eat('{') {
                    return Err(self.error("expected `{` after `\\u`"));
                }
                let digits = self.take_while(|ch| ch.is_ascii_hexdigit(), 6);
                if !self.eat('}') {
                    return Err(self.error("expected `}` to close `\\u{..}`"));
                }
                self.code_point(digits)
            }
            _ => Err(self.error("unknown string escape")),
        }
    }

    fn take_while(&mut self, accept: impl Fn(char) -> bool, max: usize) -> &'a str {
        let start = self.pos;
        while self.pos - start < max && self.peek().is_some_and(&accept) {
            self.bump();
        }
        &self.text[start..self.pos]
    }

    fn code_point(&self, digits: &str) -> Result<char, Error> {
        u32::from_str_radix(digits, 16)
            .ok()
            .and_then(char::from_u32)
            .ok_or_else(|| self.error("invalid character escape"))
    }

    /// `r"..."` or `r#"..."#`; `None` when no raw string starts here.
    fn raw_string(&mut self) -> Result<Option<String>, Error> {
        let rest = self.rest();
        let Some(after_r) = rest.strip_prefix('r') else {
            return Ok(None);
        };
        let hashes = after_r.len() - after_r.trim_start_matches('#').len();
        if !after_r[hashes..].starts_with('"') {
            return Ok(None);
        }
        let body = &after_r[hashes + 1..];
        let close = format!("\"{}", "#".repeat(hashes));
        let Some(end) = body.find(&close) else {
            return Err(self.error("this raw string is never closed"));
        };
        let text = &body[..end];
        self.line += text.matches('\n').count() as u32;
        self.pos += 1 + hashes + 1 + end + close.len();
        Ok(Some(text.to_string()))
    }

    fn number(&mut self) -> Result<Kind, Error> {
        let start = self.pos;
        if matches!(self.peek(), Some('+' | '-')) {
            self.bump();
        }
        let digits_start = self.pos;
        for (prefix, radix) in [("0x", 16), ("0b", 2), ("0o", 8)] {
            if self.rest().starts_with(prefix) {
                self.pos += 2;
                let digits =
                    self.take_while(|ch| ch.is_ascii_alphanumeric() || ch == '_', usize::MAX);
                let sign = &self.text[start..digits_start];
                let literal = format!("{sign}{}", digits.replace('_', ""));
                return i64::from_str_radix(&literal, radix)
                    .map(Kind::Int)
                    .map_err(|_| self.error("invalid integer"));
            }
        }
        let mut float = false;
        while let Some(ch) = self.peek() {
            match ch {
                '0'..='9' | '_' => {}
                '.' => float = true,
                'e' | 'E' => {
                    float = true;
                    self.bump();
                    if !matches!(self.peek(), Some('+' | '-')) {
                        continue;
                    }
                }
                _ => break,
            }
            self.bump();
        }
        let literal = self.text[start..self.pos].replace('_', "");
        if float {
            match literal.parse::<f64>() {
                Ok(value) if value.is_finite() => Ok(Kind::Float(value)),
                _ => Err(self.error(format!("invalid number `{literal}`"))),
            }
        } else {
            literal
                .parse::<i64>()
                .map(Kind::Int)
                .map_err(|_| self.error(format!("invalid number `{literal}`")))
        }
    }
}
