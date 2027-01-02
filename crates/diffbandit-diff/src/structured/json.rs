//! Zero-dependency JSON / JSONC parser, canonical sorted-key formatter,
//! reordered-key counter, and type-change annotator.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum JsonVal {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<JsonVal>),
    /// Preserves insertion order so we can count reordered-only keys accurately.
    Obj(Vec<(String, JsonVal)>),
}

impl JsonVal {
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::Num(_) => "number",
            Self::Str(_) => "string",
            Self::Arr(_) => "array",
            Self::Obj(_) => "object",
        }
    }

    pub fn as_obj_map(&self) -> Option<BTreeMap<&str, &JsonVal>> {
        match self {
            Self::Obj(entries) => {
                let mut m = BTreeMap::new();
                for (k, v) in entries {
                    m.insert(k.as_str(), v);
                }
                Some(m)
            }
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

struct Parser<'a> {
    b: &'a [u8],
    pos: usize,
    allow_comments: bool,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str, allow_comments: bool) -> Self {
        Self {
            b: src.as_bytes(),
            pos: 0,
            allow_comments,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.b.len() {
            match self.b[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                b'/' if self.allow_comments && self.pos + 1 < self.b.len() => {
                    if self.b[self.pos + 1] == b'/' {
                        self.pos += 2;
                        while self.pos < self.b.len() && self.b[self.pos] != b'\n' {
                            self.pos += 1;
                        }
                    } else if self.b[self.pos + 1] == b'*' {
                        self.pos += 2;
                        while self.pos + 1 < self.b.len()
                            && !(self.b[self.pos] == b'*' && self.b[self.pos + 1] == b'/')
                        {
                            self.pos += 1;
                        }
                        if self.pos + 1 < self.b.len() {
                            self.pos += 2;
                        }
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    fn parse_val(&mut self, depth: usize) -> Option<JsonVal> {
        if depth > 128 {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'{' => self.parse_obj(depth + 1),
            b'[' => self.parse_arr(depth + 1),
            b'"' => self.parse_str().map(JsonVal::Str),
            b't' => self.eat_lit(b"true").then_some(JsonVal::Bool(true)),
            b'f' => self.eat_lit(b"false").then_some(JsonVal::Bool(false)),
            b'n' => self.eat_lit(b"null").then_some(JsonVal::Null),
            b'-' | b'0'..=b'9' => self.parse_num().map(JsonVal::Num),
            _ => None,
        }
    }

    fn eat_lit(&mut self, lit: &[u8]) -> bool {
        if self.b[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }

    fn parse_str(&mut self) -> Option<String> {
        if self.peek()? != b'"' {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            self.pos += 1;
            if c == b'"' {
                return Some(out);
            }
            if c == b'\\' {
                let esc = *self.b.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex = std::str::from_utf8(self.b.get(self.pos..self.pos + 4)?).ok()?;
                        let code = u16::from_str_radix(hex, 16).ok()?;
                        self.pos += 4;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.b.get(self.pos..self.pos + 2) == Some(b"\\u")
                        {
                            let h2 =
                                std::str::from_utf8(self.b.get(self.pos + 2..self.pos + 6)?)
                                    .ok()?;
                            let low = u16::from_str_radix(h2, 16).ok()?;
                            self.pos += 6;
                            let cp =
                                0x10000 + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            out.push(char::from_u32(cp)?);
                        } else {
                            out.push(char::from_u32(code as u32)?);
                        }
                    }
                    _ => return None,
                }
            } else if c < 0x20 {
                return None;
            } else {
                // Decode valid UTF-8 chunk starting at `self.pos - 1`.
                let start = self.pos - 1;
                while self.pos < self.b.len()
                    && self.b[self.pos] != b'"'
                    && self.b[self.pos] != b'\\'
                    && self.b[self.pos] >= 0x20
                {
                    self.pos += 1;
                }
                out.push_str(std::str::from_utf8(&self.b[start..self.pos]).ok()?);
            }
        }
        None
    }

    fn parse_num(&mut self) -> Option<String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return None,
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        std::str::from_utf8(&self.b[start..self.pos])
            .ok()
            .map(String::from)
    }

    fn parse_arr(&mut self, depth: usize) -> Option<JsonVal> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Some(JsonVal::Arr(items));
            }
            items.push(self.parse_val(depth)?);
            self.skip_ws();
            match self.peek()? {
                b',' => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.allow_comments && self.peek() == Some(b']') {
                        self.pos += 1;
                        return Some(JsonVal::Arr(items));
                    }
                }
                b']' => {
                    self.pos += 1;
                    return Some(JsonVal::Arr(items));
                }
                _ => return None,
            }
        }
    }

    fn parse_obj(&mut self, depth: usize) -> Option<JsonVal> {
        self.pos += 1; // '{'
        let mut entries = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Some(JsonVal::Obj(entries));
            }
            let k = self.parse_str()?;
            self.skip_ws();
            if self.peek()? != b':' {
                return None;
            }
            self.pos += 1;
            let v = self.parse_val(depth)?;
            entries.push((k, v));
            self.skip_ws();
            match self.peek()? {
                b',' => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.allow_comments && self.peek() == Some(b'}') {
                        self.pos += 1;
                        return Some(JsonVal::Obj(entries));
                    }
                }
                b'}' => {
                    self.pos += 1;
                    return Some(JsonVal::Obj(entries));
                }
                _ => return None,
            }
        }
    }
}

pub fn parse_json(src: &str, allow_comments: bool) -> Option<JsonVal> {
    let mut p = Parser::new(src, allow_comments);
    let val = p.parse_val(0)?;
    p.skip_ws();
    (p.pos == p.b.len()).then_some(val)
}

fn escape_json_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn format_canonical(val: &JsonVal, peer: Option<&JsonVal>, indent: usize, out: &mut String) {
    let type_mismatch = peer.is_some_and(|p| p.type_name() != val.type_name());
    match val {
        JsonVal::Null => out.push_str("null"),
        JsonVal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JsonVal::Num(n) => out.push_str(n),
        JsonVal::Str(s) => escape_json_str(s, out),
        JsonVal::Arr(items) => {
            if items.is_empty() {
                out.push_str("[]");
            } else {
                out.push_str("[\n");
                let peer_items = match peer {
                    Some(JsonVal::Arr(pi)) => Some(pi.as_slice()),
                    _ => None,
                };
                for (i, item) in items.iter().enumerate() {
                    for _ in 0..indent + 2 {
                        out.push(' ');
                    }
                    format_canonical(item, peer_items.and_then(|pi| pi.get(i)), indent + 2, out);
                    if i + 1 < items.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                for _ in 0..indent {
                    out.push(' ');
                }
                out.push(']');
            }
        }
        JsonVal::Obj(entries) => {
            if entries.is_empty() {
                out.push_str("{}");
            } else {
                // Stable sort by key so duplicate keys are all kept, in
                // their original relative order, instead of the last one
                // silently replacing the rest in a map.
                let mut sorted: Vec<(&String, &JsonVal)> =
                    entries.iter().map(|(k, v)| (k, v)).collect();
                sorted.sort_by(|a, b| a.0.cmp(b.0));
                let peer_map = peer.and_then(|p| p.as_obj_map());
                out.push_str("{\n");
                let total = sorted.len();
                for (idx, (k, v)) in sorted.into_iter().enumerate() {
                    for _ in 0..indent + 2 {
                        out.push(' ');
                    }
                    escape_json_str(k, out);
                    out.push_str(": ");
                    format_canonical(
                        v,
                        peer_map.as_ref().and_then(|m| m.get(k.as_str()).copied()),
                        indent + 2,
                        out,
                    );
                    if idx + 1 < total {
                        out.push(',');
                    }
                    out.push('\n');
                }
                for _ in 0..indent {
                    out.push(' ');
                }
                out.push('}');
            }
        }
    }
    if type_mismatch && !matches!(val, JsonVal::Obj(_) | JsonVal::Arr(_)) {
        out.push_str(&format!("  /* {} */", val.type_name()));
    }
}

fn count_reordered(a: &JsonVal, b: &JsonVal) -> usize {
    match (a, b) {
        (JsonVal::Obj(ea), JsonVal::Obj(eb)) => {
            let mut pos_b: BTreeMap<&str, usize> = BTreeMap::new();
            let mut map_b: BTreeMap<&str, &JsonVal> = BTreeMap::new();
            for (i, (k, v)) in eb.iter().enumerate() {
                pos_b.insert(k.as_str(), i);
                map_b.insert(k.as_str(), v);
            }
            // Count keys whose relative order changed between `ea` and `eb`.
            let common_a: Vec<&str> = ea
                .iter()
                .map(|(k, _)| k.as_str())
                .filter(|k| pos_b.contains_key(k))
                .collect();
            let mut common_b: Vec<&str> = eb
                .iter()
                .map(|(k, _)| k.as_str())
                .filter(|k| ea.iter().any(|(ka, _)| ka == k))
                .collect();
            common_b.dedup();
            let mut reordered = 0usize;
            for (i, k) in common_a.iter().enumerate() {
                if common_b.get(i) != Some(k) {
                    reordered += 1;
                }
            }
            for (k, va) in ea {
                if let Some(&vb) = map_b.get(k.as_str()) {
                    reordered += count_reordered(va, vb);
                }
            }
            reordered
        }
        (JsonVal::Arr(aa), JsonVal::Arr(ab)) => aa
            .iter()
            .zip(ab.iter())
            .map(|(x, y)| count_reordered(x, y))
            .sum(),
        _ => 0,
    }
}

pub fn project_json(
    left_src: &str,
    right_src: &str,
    allow_comments: bool,
) -> Option<(String, String, String, usize)> {
    let l_empty = left_src.trim().is_empty();
    let r_empty = right_src.trim().is_empty();
    if l_empty && r_empty {
        return None;
    }
    let lv = if l_empty {
        None
    } else {
        Some(parse_json(left_src, allow_comments)?)
    };
    let rv = if r_empty {
        None
    } else {
        Some(parse_json(right_src, allow_comments)?)
    };
    let reordered = match (&lv, &rv) {
        (Some(a), Some(b)) => count_reordered(a, b),
        _ => 0,
    };
    let mut left_out = String::new();
    let mut right_out = String::new();
    if let Some(ref a) = lv {
        format_canonical(a, rv.as_ref(), 0, &mut left_out);
        left_out.push('\n');
    }
    if let Some(ref b) = rv {
        format_canonical(b, lv.as_ref(), 0, &mut right_out);
        right_out.push('\n');
    }
    let label = if allow_comments { "jsonc" } else { "json" };
    let summary = if reordered > 0 {
        format!("{label} · {reordered} reordered keys hidden")
    } else {
        format!("{label} · canonical sorted")
    };
    Some((left_out, right_out, summary, reordered))
}
