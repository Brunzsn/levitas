//! Small dependency-free TOML subset parser used for manifests, lockfiles,
//! user configuration, and local registry indexes.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum TomlValue {
    String(String),
    Integer(i64),
    Float(f64),
    Bool(bool),
    Array(Vec<TomlValue>),
    Table(TomlTable),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TomlTable {
    pub entries: BTreeMap<String, TomlValue>,
}

impl TomlTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, key: &str) -> Option<&TomlValue> {
        self.entries.get(key)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut TomlValue> {
        self.entries.get_mut(key)
    }

    pub fn insert(&mut self, key: impl Into<String>, value: TomlValue) {
        self.entries.insert(key.into(), value);
    }

    pub fn as_table(&self) -> Option<&TomlTable> {
        Some(self)
    }
}

impl TomlValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            TomlValue::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_table(&self) -> Option<&TomlTable> {
        match self {
            TomlValue::Table(t) => Some(t),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[TomlValue]> {
        match self {
            TomlValue::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            TomlValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

#[derive(Clone)]
enum PathElem {
    Key(String),
    Index(usize),
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

pub fn parse(src: &str) -> Result<TomlTable, String> {
    let mut parser = Parser { src, bytes: src.as_bytes(), pos: 0, line: 1 };
    parser.parse_document()
}

impl<'a> Parser<'a> {
    fn err(&self, msg: impl Into<String>) -> String {
        format!("line {}: {}", self.line, msg.into())
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn starts_with(&self, s: &str) -> bool {
        self.src[self.pos..].starts_with(s)
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
        }
        Some(b)
    }

    fn skip_inline_ws(&mut self) {
        while let Some(b) = self.peek() {
            if b == b' ' || b == b'\t' || b == b'\r' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn skip_comment(&mut self) {
        if self.peek() == Some(b'#') {
            while let Some(b) = self.peek() {
                if b == b'\n' {
                    break;
                }
                self.pos += 1;
            }
        }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(b) = self.peek() {
                if b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'#') {
                self.skip_comment();
                continue;
            }
            break;
        }
    }

    fn skip_ws_in_value(&mut self) {
        loop {
            while let Some(b) = self.peek() {
                if b == b' ' || b == b'\t' || b == b'\r' || b == b'\n' {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'#') {
                self.skip_comment();
                continue;
            }
            break;
        }
    }

    fn parse_document(&mut self) -> Result<TomlTable, String> {
        let mut root = TomlTable::new();
        let mut current: Vec<PathElem> = Vec::new();
        loop {
            self.skip_ws_and_comments();
            let Some(b) = self.peek() else { break };
            if b == b'[' {
                if self.starts_with("[[") {
                    self.pos += 2;
                    let keys = self.parse_key_path()?;
                    self.skip_inline_ws();
                    if !self.starts_with("]]") {
                        return Err(self.err("expected ']]' after array-of-tables header"));
                    }
                    self.pos += 2;
                    let last = keys.last().cloned().ok_or_else(|| self.err("empty table header"))?;
                    let parent_keys = &keys[..keys.len() - 1];
                    let mut path = Vec::new();
                    for k in parent_keys {
                        path.push(PathElem::Key(k.clone()));
                    }
                    let parent = get_or_create_table(&mut root, &path, self.line)?;
                    let arr = parent
                        .entries
                        .entry(last.clone())
                        .or_insert_with(|| TomlValue::Array(Vec::new()));
                    let TomlValue::Array(items) = arr else {
                        return Err(self.err(format!("key '{}' is not an array of tables", last)));
                    };
                    items.push(TomlValue::Table(TomlTable::new()));
                    let index = items.len() - 1;
                    path.push(PathElem::Key(last));
                    path.push(PathElem::Index(index));
                    current = path;
                } else {
                    self.pos += 1;
                    let keys = self.parse_key_path()?;
                    self.skip_inline_ws();
                    if self.peek() != Some(b']') {
                        return Err(self.err("expected ']' after table header"));
                    }
                    self.pos += 1;
                    let mut path = Vec::new();
                    for k in keys {
                        path.push(PathElem::Key(k));
                    }
                    let _ = get_or_create_table(&mut root, &path, self.line)?;
                    current = path;
                }
                self.skip_inline_ws();
                self.skip_comment();
                if let Some(b) = self.peek() {
                    if b != b'\n' && b != b'\r' {
                        return Err(self.err("unexpected characters after table header"));
                    }
                }
                continue;
            }
            let key_line = self.line;
            let keys = self.parse_key_path()?;
            self.skip_inline_ws();
            if self.peek() != Some(b'=') {
                return Err(self.err("expected '=' after key"));
            }
            self.bump();
            self.skip_inline_ws();
            let value = self.parse_value()?;
            let mut full = current.clone();
            for k in &keys[..keys.len() - 1] {
                full.push(PathElem::Key(k.clone()));
            }
            let last = keys.last().cloned().ok_or_else(|| self.err("empty key"))?;
            let table = get_or_create_table(&mut root, &full, key_line)?;
            if table.entries.contains_key(&last) {
                return Err(self.err(format!("duplicate key '{}'", last)));
            }
            table.entries.insert(last, value);
            self.skip_inline_ws();
            self.skip_comment();
            if let Some(b) = self.peek() {
                if b != b'\n' && b != b'\r' {
                    return Err(self.err("unexpected characters after value"));
                }
            }
        }
        Ok(root)
    }

    fn parse_key_path(&mut self) -> Result<Vec<String>, String> {
        let mut keys = Vec::new();
        loop {
            self.skip_inline_ws();
            let key = self.parse_key()?;
            keys.push(key);
            self.skip_inline_ws();
            if self.peek() == Some(b'.') {
                self.bump();
                continue;
            }
            break;
        }
        Ok(keys)
    }

    fn parse_key(&mut self) -> Result<String, String> {
        match self.peek() {
            Some(b'"') => self.parse_basic_string(),
            Some(b'\'') => self.parse_literal_string(),
            Some(b) if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' => {
                let start = self.pos;
                while let Some(b) = self.peek() {
                    if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Ok(self.src[start..self.pos].to_string())
            }
            _ => Err(self.err("expected key")),
        }
    }

    fn parse_value(&mut self) -> Result<TomlValue, String> {
        // values can be preceded by newlines inside arrays, but at top level
        // the caller already skipped inline whitespace.
        match self.peek() {
            Some(b'"') => Ok(TomlValue::String(self.parse_basic_string()?)),
            Some(b'\'') => Ok(TomlValue::String(self.parse_literal_string()?)),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_inline_table(),
            Some(b't') if self.starts_with("true") => {
                self.pos += 4;
                Ok(TomlValue::Bool(true))
            }
            Some(b'f') if self.starts_with("false") => {
                self.pos += 5;
                Ok(TomlValue::Bool(false))
            }
            Some(b) if b == b'+' || b == b'-' || b.is_ascii_digit() => self.parse_number(),
            _ => Err(self.err("expected value")),
        }
    }

    fn parse_array(&mut self) -> Result<TomlValue, String> {
        self.bump(); // [
        let mut items = Vec::new();
        loop {
            self.skip_ws_in_value();
            if self.peek() == Some(b']') {
                self.bump();
                break;
            }
            let value = self.parse_value()?;
            items.push(value);
            self.skip_ws_in_value();
            match self.peek() {
                Some(b',') => {
                    self.bump();
                }
                Some(b']') => {
                    self.bump();
                    break;
                }
                _ => return Err(self.err("expected ',' or ']' in array")),
            }
        }
        Ok(TomlValue::Array(items))
    }

    fn parse_inline_table(&mut self) -> Result<TomlValue, String> {
        self.bump(); // {
        let mut table = TomlTable::new();
        loop {
            self.skip_ws_in_value();
            if self.peek() == Some(b'}') {
                self.bump();
                break;
            }
            let keys = self.parse_key_path()?;
            self.skip_inline_ws();
            if self.peek() != Some(b'=') {
                return Err(self.err("expected '=' in inline table"));
            }
            self.bump();
            self.skip_inline_ws();
            let value = self.parse_value()?;
            let last = keys.last().cloned().ok_or_else(|| self.err("empty key in inline table"))?;
            if keys.len() == 1 {
                if table.entries.contains_key(&last) {
                    return Err(self.err(format!("duplicate key '{}' in inline table", last)));
                }
                table.entries.insert(last, value);
            } else {
                // Build nested inline table value directly.
                let mut nested = TomlTable::new();
                nested.entries.insert(last, value);
                for k in keys[..keys.len() - 1].iter().rev() {
                    let mut t = TomlTable::new();
                    t.entries.insert(k.clone(), TomlValue::Table(nested));
                    nested = t;
                }
                merge_table(&mut table, nested, self.line)?;
            }
            self.skip_ws_in_value();
            match self.peek() {
                Some(b',') => {
                    self.bump();
                }
                Some(b'}') => {
                    self.bump();
                    break;
                }
                _ => return Err(self.err("expected ',' or '}' in inline table")),
            }
        }
        Ok(TomlValue::Table(table))
    }

    fn parse_basic_string(&mut self) -> Result<String, String> {
        if self.starts_with("\"\"\"") {
            self.pos += 3;
            let start = self.pos;
            while !self.starts_with("\"\"\"") {
                if self.peek().is_none() {
                    return Err(self.err("unterminated multiline string"));
                }
                self.bump();
            }
            let raw = &self.src[start..self.pos];
            self.pos += 3;
            return unescape_basic(raw).map_err(|e| self.err(e));
        }
        self.bump(); // opening quote
        let mut out = String::new();
        loop {
            let Some(b) = self.peek() else {
                return Err(self.err("unterminated string"));
            };
            if b == b'"' {
                self.bump();
                return Ok(out);
            }
            if b == b'\n' {
                return Err(self.err("newline in string"));
            }
            if b == b'\\' {
                self.bump();
                let Some(esc) = self.bump() else {
                    return Err(self.err("unterminated escape"));
                };
                match esc {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' => out.push('\u{8}'),
                    b'f' => out.push('\u{c}'),
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'u' => {
                        let cp = self.read_hex(4)?;
                        let ch = char::from_u32(cp).ok_or_else(|| self.err("invalid unicode escape"))?;
                        out.push(ch);
                    }
                    b'U' => {
                        let cp = self.read_hex(8)?;
                        let ch = char::from_u32(cp).ok_or_else(|| self.err("invalid unicode escape"))?;
                        out.push(ch);
                    }
                    _ => return Err(self.err("invalid escape sequence")),
                }
            } else {
                let start = self.pos;
                self.bump();
                // Copy one UTF-8 scalar faithfully.
                while self.pos < self.bytes.len() && (self.bytes[self.pos] & 0xC0) == 0x80 {
                    self.pos += 1;
                }
                out.push_str(&self.src[start..self.pos]);
            }
        }
    }

    fn read_hex(&mut self, n: usize) -> Result<u32, String> {
        let mut value = 0u32;
        for _ in 0..n {
            let Some(b) = self.bump() else {
                return Err(self.err("incomplete unicode escape"));
            };
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as u32,
                b'a'..=b'f' => (b - b'a' + 10) as u32,
                b'A'..=b'F' => (b - b'A' + 10) as u32,
                _ => return Err(self.err("invalid unicode escape")),
            };
            value = value * 16 + digit;
        }
        Ok(value)
    }

    fn parse_literal_string(&mut self) -> Result<String, String> {
        if self.starts_with("'''") {
            self.pos += 3;
            let start = self.pos;
            while !self.starts_with("'''") {
                if self.peek().is_none() {
                    return Err(self.err("unterminated multiline literal string"));
                }
                self.bump();
            }
            let raw = self.src[start..self.pos].to_string();
            self.pos += 3;
            return Ok(raw);
        }
        self.bump();
        let start = self.pos;
        loop {
            let Some(b) = self.peek() else {
                return Err(self.err("unterminated literal string"));
            };
            if b == b'\'' {
                let s = self.src[start..self.pos].to_string();
                self.pos += 1;
                return Ok(s);
            }
            if b == b'\n' {
                return Err(self.err("newline in literal string"));
            }
            self.bump();
        }
    }

    fn parse_number(&mut self) -> Result<TomlValue, String> {
        let start = self.pos;
        if let Some(b) = self.peek() {
            if b == b'+' || b == b'-' {
                self.bump();
            }
        }
        let mut is_float = false;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || b == b'_' {
                self.bump();
            } else if b == b'.' || b == b'e' || b == b'E' {
                is_float = true;
                self.bump();
                if (b == b'e' || b == b'E') && matches!(self.peek(), Some(b'+') | Some(b'-')) {
                    self.bump();
                }
            } else {
                break;
            }
        }
        let raw = self.src[start..self.pos].replace('_', "");
        if raw.is_empty() || raw == "+" || raw == "-" {
            return Err(self.err("invalid number"));
        }
        if is_float {
            raw.parse::<f64>().map(TomlValue::Float).map_err(|_| self.err("invalid float"))
        } else {
            raw.parse::<i64>().map(TomlValue::Integer).map_err(|_| self.err("invalid integer"))
        }
    }
}

fn unescape_basic(raw: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let Some(esc) = chars.next() else {
            return Err("unterminated escape".to_string());
        };
        match esc {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{8}'),
            'f' => out.push('\u{c}'),
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '\n' => {
                // line-ending backslash: skip following whitespace
                while matches!(chars.peek(), Some(' ') | Some('\t') | Some('\r') | Some('\n')) {
                    chars.next();
                }
            }
            _ => return Err("invalid escape sequence".to_string()),
        }
    }
    Ok(out)
}

fn get_or_create_table<'a>(
    root: &'a mut TomlTable,
    path: &[PathElem],
    line: usize,
) -> Result<&'a mut TomlTable, String> {
    let mut current = root;
    let mut i = 0usize;
    while i < path.len() {
        match &path[i] {
            PathElem::Key(key) => {
                let explicit_index = match path.get(i + 1) {
                    Some(PathElem::Index(idx)) => Some(*idx),
                    _ => None,
                };
                let entry = current
                    .entries
                    .entry(key.clone())
                    .or_insert_with(|| {
                        if explicit_index.is_some() {
                            TomlValue::Array(Vec::new())
                        } else {
                            TomlValue::Table(TomlTable::new())
                        }
                    });
                match entry {
                    TomlValue::Table(t) => {
                        current = t;
                    }
                    TomlValue::Array(items) => {
                        let idx = match explicit_index {
                            Some(idx) => idx,
                            None => items.len().checked_sub(1).unwrap_or(0),
                        };
                        if explicit_index.is_some() {
                            while items.len() <= idx {
                                items.push(TomlValue::Table(TomlTable::new()));
                            }
                        }
                        let Some(TomlValue::Table(t)) = items.get_mut(idx) else {
                            return Err(format!("line {}: key '{}' is not a table", line, key));
                        };
                        current = t;
                    }
                    _ => return Err(format!("line {}: key '{}' is not a table", line, key)),
                }
                if explicit_index.is_some() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            PathElem::Index(_) => {
                return Err(format!("line {}: internal table path error", line));
            }
        }
    }
    Ok(current)
}

fn merge_table(dst: &mut TomlTable, src: TomlTable, line: usize) -> Result<(), String> {
    for (k, v) in src.entries {
        match (dst.entries.get_mut(&k), v) {
            (Some(TomlValue::Table(d)), TomlValue::Table(s)) => merge_table(d, s, line)?,
            (Some(_), _) => return Err(format!("line {}: duplicate key '{}'", line, k)),
            (None, v) => {
                dst.entries.insert(k, v);
            }
        }
    }
    Ok(())
}

/// Escape and quote a TOML basic string.
pub fn quote_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
