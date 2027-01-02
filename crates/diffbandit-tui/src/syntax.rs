//! Stateful, zero-dependency multi-line syntax highlighter for crisp editor-grade
//! readability inside diff panes.
//!
//! Pre-tokenizes each file once into compact 1-byte [`TokenKind`] arrays per
//! line so per-frame rendering is O(1) lookup with zero allocations, while
//! accurately tracking multi-line constructs:
//! - Nested Rust `/* /* */ */` and C-style `/* */` block comments
//! - Rust raw strings (`r#"..."#`), lifetimes (`'a`), char literals, attributes, macros
//! - Lua `--[[ ... ]]` / `--[=[ ... ]=]` multi-line comments and long strings
//! - Python / TOML `"""..."""` and `'''...'''` triple-quoted strings
//! - JS/TS/Go backtick template/raw strings
//! - JSON/TOML/YAML property keys vs values and TOML `[sections]`
//! - Markdown headings, inline code, and embedded fenced code blocks (```` ```lang ````)

use diffbandit_gfx::Rgb;

use crate::theme::Theme;

/// Compact 1-byte semantic token classification.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TokenKind {
    #[default]
    Normal = 0,
    Keyword = 1,
    String = 2,
    Comment = 3,
    Number = 4,
    Type = 5,
    Function = 6,
    Macro = 7,
    Constant = 8,
    Operator = 9,
    Property = 10,
    Lifetime = 11,
    Heading = 12,
}

impl TokenKind {
    #[inline]
    pub const fn color(self, theme: &Theme) -> Rgb {
        match self {
            Self::Normal => theme.fg,
            Self::Keyword => theme.syn_keyword,
            Self::String => theme.syn_string,
            Self::Comment => theme.syn_comment,
            Self::Number => theme.syn_number,
            Self::Type => theme.syn_type,
            Self::Function => theme.syn_function,
            Self::Macro => theme.syn_macro,
            Self::Constant => theme.syn_constant,
            Self::Operator => theme.syn_operator,
            Self::Property => theme.syn_property,
            Self::Lifetime => theme.syn_lifetime,
            Self::Heading => theme.syn_heading,
        }
    }

    #[inline]
    pub const fn is_italic(self) -> bool {
        matches!(self, Self::Comment)
    }

    #[inline]
    pub const fn is_bold(self) -> bool {
        matches!(self, Self::Heading)
    }
}

/// Supported language grammars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    Lua,
    JsTs,
    Python,
    Go,
    CCpp,
    JavaKotlin,
    Shell,
    Json,
    Toml,
    Yaml,
    Markdown,
    HtmlCss,
    Sql,
    Plain,
}

impl Lang {
    pub fn from_path(path: &str) -> Self {
        let filename = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let lower_name = filename.to_ascii_lowercase();
        match lower_name.as_str() {
            "makefile" | "gnumakefile" | "dockerfile" | ".bashrc" | ".zshrc" | ".profile"
            | ".env" | ".gitignore" | ".gitattributes" => return Self::Shell,
            "cargo.lock" => return Self::Toml,
            _ => {}
        }
        let ext = filename
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        Self::from_name(&ext)
    }

    pub fn from_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "rs" | "rust" => Self::Rust,
            "lua" => Self::Lua,
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "javascript" | "typescript" => {
                Self::JsTs
            }
            "py" | "pyi" | "python" | "rb" | "ruby" => Self::Python,
            "go" | "golang" => Self::Go,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "zig" | "m" | "mm" => Self::CCpp,
            "java" | "kt" | "kts" | "kotlin" | "cs" | "csharp" | "swift" | "scala" => {
                Self::JavaKotlin
            }
            "sh" | "bash" | "zsh" | "fish" | "shell" | "nix" => Self::Shell,
            "json" | "jsonc" => Self::Json,
            "toml" | "ini" | "cfg" | "conf" => Self::Toml,
            "yaml" | "yml" => Self::Yaml,
            "md" | "markdown" | "mdx" => Self::Markdown,
            "html" | "htm" | "xml" | "svg" | "css" | "scss" | "qml" => Self::HtmlCss,
            "sql" => Self::Sql,
            _ => Self::Plain,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum LexState {
    #[default]
    Normal,
    BlockComment {
        depth: u8,
    },
    LuaLongComment {
        eqs: u8,
    },
    LuaLongString {
        eqs: u8,
    },
    RustRawString {
        hashes: u8,
    },
    TripleString {
        quote: u8,
    },
    BacktickString,
    HtmlComment,
    MdFence {
        lang: Lang,
        inner: Box<LexState>,
    },
}

/// Pre-tokenize every line of a document with full multi-line state tracking.
pub fn highlight_document<S: AsRef<str>>(lines: &[S], lang: Lang) -> Vec<Vec<TokenKind>> {
    if lang == Lang::Plain {
        return lines
            .iter()
            .map(|l| vec![TokenKind::Normal; l.as_ref().len()])
            .collect();
    }
    let mut state = LexState::Normal;
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        out.push(lex_line(line.as_ref(), lang, &mut state));
    }
    out
}

fn is_keyword(lang: Lang, word: &str) -> bool {
    match lang {
        Lang::Rust => matches!(
            word,
            "fn" | "let"
                | "mut"
                | "pub"
                | "struct"
                | "enum"
                | "impl"
                | "trait"
                | "for"
                | "in"
                | "while"
                | "loop"
                | "if"
                | "else"
                | "match"
                | "return"
                | "break"
                | "continue"
                | "use"
                | "mod"
                | "const"
                | "static"
                | "type"
                | "where"
                | "async"
                | "await"
                | "move"
                | "ref"
                | "self"
                | "super"
                | "crate"
                | "unsafe"
                | "extern"
                | "as"
                | "dyn"
                | "union"
        ),
        Lang::Lua => matches!(
            word,
            "local"
                | "function"
                | "end"
                | "if"
                | "then"
                | "elseif"
                | "else"
                | "for"
                | "in"
                | "do"
                | "while"
                | "repeat"
                | "until"
                | "return"
                | "break"
                | "goto"
                | "and"
                | "or"
                | "not"
        ),
        Lang::JsTs => matches!(
            word,
            "function"
                | "let"
                | "const"
                | "var"
                | "if"
                | "else"
                | "for"
                | "of"
                | "in"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "return"
                | "break"
                | "continue"
                | "import"
                | "export"
                | "from"
                | "as"
                | "class"
                | "extends"
                | "implements"
                | "interface"
                | "type"
                | "enum"
                | "namespace"
                | "readonly"
                | "private"
                | "public"
                | "protected"
                | "static"
                | "async"
                | "await"
                | "new"
                | "try"
                | "catch"
                | "finally"
                | "throw"
                | "typeof"
                | "keyof"
                | "instanceof"
                | "this"
                | "super"
                | "yield"
                | "delete"
                | "void"
        ),
        Lang::Python => matches!(
            word,
            "def"
                | "class"
                | "if"
                | "elif"
                | "else"
                | "for"
                | "in"
                | "while"
                | "return"
                | "yield"
                | "import"
                | "from"
                | "as"
                | "with"
                | "try"
                | "except"
                | "finally"
                | "raise"
                | "pass"
                | "break"
                | "continue"
                | "and"
                | "or"
                | "not"
                | "is"
                | "lambda"
                | "async"
                | "await"
                | "global"
                | "nonlocal"
                | "assert"
                | "del"
                | "match"
                | "case"
                | "end"
                | "module"
                | "do"
        ),
        Lang::Go => matches!(
            word,
            "func"
                | "var"
                | "const"
                | "type"
                | "struct"
                | "interface"
                | "map"
                | "chan"
                | "package"
                | "import"
                | "if"
                | "else"
                | "for"
                | "range"
                | "switch"
                | "case"
                | "default"
                | "select"
                | "return"
                | "break"
                | "continue"
                | "fallthrough"
                | "defer"
                | "go"
                | "goto"
        ),
        Lang::CCpp => matches!(
            word,
            "if" | "else"
                | "for"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "return"
                | "break"
                | "continue"
                | "goto"
                | "struct"
                | "union"
                | "enum"
                | "class"
                | "namespace"
                | "template"
                | "typename"
                | "typedef"
                | "using"
                | "const"
                | "constexpr"
                | "static"
                | "extern"
                | "inline"
                | "virtual"
                | "override"
                | "final"
                | "public"
                | "private"
                | "protected"
                | "new"
                | "delete"
                | "sizeof"
                | "auto"
                | "pub"
                | "fn"
                | "var"
                | "defer"
                | "try"
                | "catch"
                | "throw"
        ),
        Lang::JavaKotlin => matches!(
            word,
            "package"
                | "import"
                | "class"
                | "interface"
                | "object"
                | "enum"
                | "record"
                | "data"
                | "sealed"
                | "fun"
                | "val"
                | "var"
                | "if"
                | "else"
                | "when"
                | "for"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "return"
                | "break"
                | "continue"
                | "public"
                | "private"
                | "protected"
                | "internal"
                | "static"
                | "final"
                | "abstract"
                | "override"
                | "open"
                | "suspend"
                | "new"
                | "this"
                | "super"
                | "try"
                | "catch"
                | "finally"
                | "throw"
                | "throws"
                | "extends"
                | "implements"
                | "in"
                | "is"
                | "as"
                | "async"
                | "await"
                | "func"
                | "let"
                | "guard"
        ),
        Lang::Shell => matches!(
            word,
            "if" | "then"
                | "elif"
                | "else"
                | "fi"
                | "for"
                | "in"
                | "do"
                | "done"
                | "while"
                | "until"
                | "case"
                | "esac"
                | "function"
                | "local"
                | "export"
                | "return"
                | "exit"
                | "set"
                | "unset"
                | "readonly"
                | "shift"
                | "source"
                | "FROM"
                | "RUN"
                | "COPY"
                | "WORKDIR"
                | "ENV"
                | "CMD"
                | "ENTRYPOINT"
        ),
        Lang::Sql => matches!(
            word.to_ascii_uppercase().as_str(),
            "SELECT"
                | "FROM"
                | "WHERE"
                | "JOIN"
                | "LEFT"
                | "RIGHT"
                | "INNER"
                | "OUTER"
                | "ON"
                | "GROUP"
                | "BY"
                | "ORDER"
                | "HAVING"
                | "LIMIT"
                | "OFFSET"
                | "INSERT"
                | "INTO"
                | "VALUES"
                | "UPDATE"
                | "SET"
                | "DELETE"
                | "CREATE"
                | "ALTER"
                | "DROP"
                | "TABLE"
                | "INDEX"
                | "VIEW"
                | "AS"
                | "AND"
                | "OR"
                | "NOT"
                | "IN"
                | "IS"
                | "EXISTS"
                | "DISTINCT"
                | "UNION"
                | "CASE"
                | "WHEN"
                | "THEN"
                | "ELSE"
                | "END"
                | "WITH"
        ),
        Lang::Json | Lang::Toml | Lang::Yaml | Lang::Markdown | Lang::HtmlCss | Lang::Plain => {
            false
        }
    }
}

fn is_constant(lang: Lang, word: &str) -> bool {
    match lang {
        Lang::Rust => matches!(word, "true" | "false" | "Some" | "None" | "Ok" | "Err"),
        Lang::Lua => matches!(word, "true" | "false" | "nil"),
        Lang::JsTs => matches!(word, "true" | "false" | "null" | "undefined" | "NaN" | "Infinity"),
        Lang::Python => matches!(word, "True" | "False" | "None" | "self" | "cls"),
        Lang::Go => matches!(word, "true" | "false" | "nil" | "iota"),
        Lang::CCpp => matches!(word, "true" | "false" | "NULL" | "nullptr"),
        Lang::JavaKotlin => matches!(word, "true" | "false" | "null" | "nil"),
        Lang::Json | Lang::Toml | Lang::Yaml => {
            matches!(word, "true" | "false" | "null" | "yes" | "no" | "on" | "off")
        }
        Lang::Sql => matches!(word.to_ascii_uppercase().as_str(), "TRUE" | "FALSE" | "NULL"),
        _ => false,
    }
}

fn is_primitive_type(lang: Lang, word: &str) -> bool {
    match lang {
        Lang::Rust => matches!(
            word,
            "bool"
                | "char"
                | "str"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "f32"
                | "f64"
                | "Self"
        ),
        Lang::JsTs => matches!(
            word,
            "string" | "number" | "boolean" | "any" | "unknown" | "never" | "object" | "symbol" | "bigint"
        ),
        Lang::Go => matches!(
            word,
            "bool"
                | "string"
                | "int"
                | "int8"
                | "int16"
                | "int32"
                | "int64"
                | "uint"
                | "uint8"
                | "uint16"
                | "uint32"
                | "uint64"
                | "uintptr"
                | "byte"
                | "rune"
                | "float32"
                | "float64"
                | "error"
                | "any"
        ),
        Lang::CCpp => matches!(
            word,
            "void"
                | "bool"
                | "char"
                | "short"
                | "int"
                | "long"
                | "float"
                | "double"
                | "signed"
                | "unsigned"
                | "size_t"
                | "ssize_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "int8_t"
                | "int16_t"
                | "int32_t"
                | "int64_t"
                | "usize"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "i32"
                | "i64"
        ),
        Lang::JavaKotlin => matches!(
            word,
            "void" | "boolean" | "byte" | "short" | "int" | "long" | "float" | "double" | "char"
        ),
        Lang::Python => matches!(
            word,
            "int" | "float" | "str" | "bool" | "bytes" | "list" | "dict" | "set" | "tuple"
        ),
        _ => false,
    }
}

fn is_screaming_const(word: &str) -> bool {
    word.len() >= 2
        && word.bytes().any(|b| b.is_ascii_uppercase())
        && word
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn is_pascal_type(word: &str) -> bool {
    word.len() >= 2
        && word.as_bytes()[0].is_ascii_uppercase()
        && word.bytes().any(|b| b.is_ascii_lowercase())
}

fn count_lua_long_open(bytes: &[u8], pos: usize) -> Option<(u8, usize)> {
    if bytes.get(pos) != Some(&b'[') {
        return None;
    }
    let mut j = pos + 1;
    while j < bytes.len() && bytes[j] == b'=' {
        j += 1;
    }
    if bytes.get(j) == Some(&b'[') {
        let eqs = (j - pos - 1).min(255) as u8;
        Some((eqs, j + 1))
    } else {
        None
    }
}

fn find_lua_long_close(bytes: &[u8], start: usize, eqs: u8) -> Option<usize> {
    let n = bytes.len();
    let eq_len = eqs as usize;
    let mut i = start;
    while i + eq_len + 1 < n {
        if bytes[i] == b']'
            && bytes[i + 1..i + 1 + eq_len].iter().all(|&b| b == b'=')
            && bytes[i + 1 + eq_len] == b']'
        {
            return Some(i + eq_len + 2);
        }
        i += 1;
    }
    None
}

fn find_rust_raw_close(bytes: &[u8], start: usize, hashes: u8) -> Option<usize> {
    let n = bytes.len();
    let h = hashes as usize;
    let mut i = start;
    while i + h < n {
        if bytes[i] == b'"' && bytes[i + 1..i + 1 + h].iter().all(|&b| b == b'#') {
            return Some(i + h + 1);
        }
        i += 1;
    }
    None
}

fn find_triple_close(bytes: &[u8], start: usize, quote: u8) -> Option<usize> {
    let n = bytes.len();
    let mut i = start;
    while i + 2 < n {
        if bytes[i] == b'\\' && i + 1 < n {
            i += 2;
            continue;
        }
        if bytes[i] == quote && bytes[i + 1] == quote && bytes[i + 2] == quote {
            return Some(i + 3);
        }
        i += 1;
    }
    None
}

fn lex_line(line: &str, lang: Lang, state: &mut LexState) -> Vec<TokenKind> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = vec![TokenKind::Normal; n];
    if n == 0 {
        return out;
    }

    // Markdown gets dedicated handling including fenced code blocks that
    // delegate directly to the embedded language's stateful lexer.
    if lang == Lang::Markdown {
        return lex_markdown_line(line, state);
    }

    // JSON / TOML / YAML dedicated clean scanners.
    match lang {
        Lang::Json => return lex_json_line(line),
        Lang::Toml => return lex_toml_line(line, state),
        Lang::Yaml => return lex_yaml_line(line),
        Lang::HtmlCss => return lex_html_css_line(line, state),
        _ => {}
    }

    let mut i = 0usize;

    // Continue any open multi-line construct from a previous line.
    match state {
        LexState::BlockComment { depth } => {
            let nested = lang == Lang::Rust;
            let mut d = *depth;
            while i < n {
                if nested && i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    d = d.saturating_add(1);
                    i += 2;
                } else if i + 1 < n && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    d = d.saturating_sub(1);
                    if d == 0 {
                        out[..i].fill(TokenKind::Comment);
                        *state = LexState::Normal;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            if d > 0 {
                out[..n].fill(TokenKind::Comment);
                *state = LexState::BlockComment { depth: d };
                return out;
            }
        }
        LexState::LuaLongComment { eqs } => {
            let eqs_val = *eqs;
            if let Some(end) = find_lua_long_close(bytes, 0, eqs_val) {
                out[..end].fill(TokenKind::Comment);
                i = end;
                *state = LexState::Normal;
            } else {
                out[..n].fill(TokenKind::Comment);
                return out;
            }
        }
        LexState::LuaLongString { eqs } => {
            let eqs_val = *eqs;
            if let Some(end) = find_lua_long_close(bytes, 0, eqs_val) {
                out[..end].fill(TokenKind::String);
                i = end;
                *state = LexState::Normal;
            } else {
                out[..n].fill(TokenKind::String);
                return out;
            }
        }
        LexState::RustRawString { hashes } => {
            let h = *hashes;
            if let Some(end) = find_rust_raw_close(bytes, 0, h) {
                out[..end].fill(TokenKind::String);
                i = end;
                *state = LexState::Normal;
            } else {
                out[..n].fill(TokenKind::String);
                return out;
            }
        }
        LexState::TripleString { quote } => {
            let q = *quote;
            if let Some(end) = find_triple_close(bytes, 0, q) {
                out[..end].fill(TokenKind::String);
                i = end;
                *state = LexState::Normal;
            } else {
                out[..n].fill(TokenKind::String);
                return out;
            }
        }
        LexState::BacktickString => {
            let mut closed = false;
            while i < n {
                if lang == Lang::JsTs && bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                let c = bytes[i];
                i += 1;
                if c == b'`' {
                    closed = true;
                    break;
                }
            }
            out[..i].fill(TokenKind::String);
            if closed {
                *state = LexState::Normal;
            } else {
                return out;
            }
        }
        _ => {}
    }

    // Track whether the previous non-space token was `.` / `:` (property/method)
    // or a function-definition keyword (`fn`, `def`, `func`, `function`, `fun`).
    let mut after_dot = false;
    let mut after_fn_kw = false;

    while i < n {
        let b = bytes[i];

        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // C/C++ preprocessor directive (#include, #define, #ifdef, ...)
        if lang == Lang::CCpp && b == b'#' && bytes[..i].iter().all(|c| c.is_ascii_whitespace()) {
            let start = i;
            i += 1;
            while i < n && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out[start..i].fill(TokenKind::Macro);
            after_dot = false;
            continue;
        }

        // Lua comments: `--[[ ... ]]` multi-line or `--` single-line
        if lang == Lang::Lua && b == b'-' && i + 1 < n && bytes[i + 1] == b'-' {
            if let Some((eqs, body_start)) = count_lua_long_open(bytes, i + 2) {
                if let Some(end) = find_lua_long_close(bytes, body_start, eqs) {
                    out[i..end].fill(TokenKind::Comment);
                    i = end;
                    continue;
                }
                out[i..n].fill(TokenKind::Comment);
                *state = LexState::LuaLongComment { eqs };
                return out;
            }
            out[i..n].fill(TokenKind::Comment);
            return out;
        }

        // SQL line comments `--`
        if lang == Lang::Sql && b == b'-' && i + 1 < n && bytes[i + 1] == b'-' {
            out[i..n].fill(TokenKind::Comment);
            return out;
        }

        // Hash line comments (Python, Shell)
        if matches!(lang, Lang::Python | Lang::Shell) && b == b'#' {
            out[i..n].fill(TokenKind::Comment);
            return out;
        }

        // C-style `//` line comment & `/* ... */` block comment
        if matches!(
            lang,
            Lang::Rust | Lang::JsTs | Lang::Go | Lang::CCpp | Lang::JavaKotlin | Lang::Sql
        ) && b == b'/'
            && i + 1 < n
        {
            if bytes[i + 1] == b'/' && lang != Lang::Sql {
                out[i..n].fill(TokenKind::Comment);
                return out;
            }
            if bytes[i + 1] == b'*' {
                let start = i;
                let nested = lang == Lang::Rust;
                let mut d = 1u8;
                i += 2;
                while i < n {
                    if nested && i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        d = d.saturating_add(1);
                        i += 2;
                    } else if i + 1 < n && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        i += 2;
                        d = d.saturating_sub(1);
                        if d == 0 {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                out[start..i].fill(TokenKind::Comment);
                if d > 0 {
                    *state = LexState::BlockComment { depth: d };
                    return out;
                }
                continue;
            }
        }

        // Rust attributes: `#[...]` and `#![...]`
        if lang == Lang::Rust
            && b == b'#'
            && ((i + 1 < n && bytes[i + 1] == b'[')
                || (i + 2 < n && bytes[i + 1] == b'!' && bytes[i + 2] == b'['))
        {
            let start = i;
            let mut brackets = 0usize;
            while i < n {
                if bytes[i] == b'[' {
                    brackets += 1;
                } else if bytes[i] == b']' {
                    brackets = brackets.saturating_sub(1);
                    if brackets == 0 {
                        i += 1;
                        break;
                    }
                }
                i += 1;
            }
            out[start..i].fill(TokenKind::Macro);
            after_dot = false;
            continue;
        }

        // Decorators / annotations: `@name` in Python, JS/TS, Java/Kotlin
        if matches!(lang, Lang::Python | Lang::JsTs | Lang::JavaKotlin)
            && b == b'@'
            && i + 1 < n
            && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
        {
            let start = i;
            i += 1;
            while i < n
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            out[start..i].fill(TokenKind::Macro);
            after_dot = false;
            continue;
        }

        // Shell variables `$VAR`, `${VAR}`
        if lang == Lang::Shell && b == b'$' {
            let start = i;
            i += 1;
            if i < n && bytes[i] == b'{' {
                i += 1;
                while i < n && bytes[i] != b'}' {
                    i += 1;
                }
                if i < n {
                    i += 1;
                }
            } else {
                while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            out[start..i].fill(TokenKind::Property);
            after_dot = false;
            continue;
        }

        // Rust raw string: `r"..."`, `r#"..."#`, `br#"..."#`
        if lang == Lang::Rust && (b == b'r' || (b == b'b' && i + 1 < n && bytes[i + 1] == b'r')) {
            let r_pos = if b == b'b' { i + 1 } else { i };
            let mut j = r_pos + 1;
            while j < n && bytes[j] == b'#' {
                j += 1;
            }
            if j < n && bytes[j] == b'"' {
                let hashes = (j - r_pos - 1).min(255) as u8;
                let start = i;
                if let Some(end) = find_rust_raw_close(bytes, j + 1, hashes) {
                    out[start..end].fill(TokenKind::String);
                    i = end;
                } else {
                    out[start..n].fill(TokenKind::String);
                    *state = LexState::RustRawString { hashes };
                    return out;
                }
                after_dot = false;
                continue;
            }
        }

        // Lua long string: `[[ ... ]]` or `[=[ ... ]=]`
        if lang == Lang::Lua {
            if let Some((eqs, body_start)) = count_lua_long_open(bytes, i) {
                let start = i;
                if let Some(end) = find_lua_long_close(bytes, body_start, eqs) {
                    out[start..end].fill(TokenKind::String);
                    i = end;
                } else {
                    out[start..n].fill(TokenKind::String);
                    *state = LexState::LuaLongString { eqs };
                    return out;
                }
                after_dot = false;
                continue;
            }
        }

        // Python triple-quoted strings `"""..."""` or `'''...'''`
        if lang == Lang::Python
            && (b == b'"' || b == b'\'')
            && i + 2 < n
            && bytes[i + 1] == b
            && bytes[i + 2] == b
        {
            let start = i;
            if let Some(end) = find_triple_close(bytes, i + 3, b) {
                out[start..end].fill(TokenKind::String);
                i = end;
            } else {
                out[start..n].fill(TokenKind::String);
                *state = LexState::TripleString { quote: b };
                return out;
            }
            after_dot = false;
            continue;
        }

        // Backtick template/raw strings in JS/TS and Go
        if matches!(lang, Lang::JsTs | Lang::Go) && b == b'`' {
            let start = i;
            i += 1;
            let mut closed = false;
            while i < n {
                if lang == Lang::JsTs && bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                let c = bytes[i];
                i += 1;
                if c == b'`' {
                    closed = true;
                    break;
                }
            }
            out[start..i].fill(TokenKind::String);
            if !closed {
                *state = LexState::BacktickString;
                return out;
            }
            after_dot = false;
            continue;
        }

        // Rust lifetimes (`'a`, `'static`) vs char literals (`'x'`, `'\n'`)
        if lang == Lang::Rust && b == b'\'' {
            let start = i;
            // Check for char literal: `'c'` or `'\x..'`
            let char_lit_end = if i + 2 < n && bytes[i + 1] == b'\\' {
                let mut j = i + 2;
                while j < n && bytes[j] != b'\'' && j - i <= 8 {
                    j += 1;
                }
                (j < n && bytes[j] == b'\'').then_some(j + 1)
            } else if i + 2 < n && bytes[i + 2] == b'\'' {
                Some(i + 3)
            } else {
                None
            };
            if let Some(end) = char_lit_end {
                out[start..end].fill(TokenKind::String);
                i = end;
                after_dot = false;
                continue;
            }
            if i + 1 < n && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_') {
                i += 2;
                while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                out[start..i].fill(TokenKind::Lifetime);
                after_dot = false;
                continue;
            }
        }

        // Standard single-line strings ("..." or '...')
        if b == b'"' || (b == b'\'' && lang != Lang::Rust) {
            let quote = b;
            let start = i;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                let c = bytes[i];
                i += 1;
                if c == quote {
                    break;
                }
            }
            out[start..i].fill(TokenKind::String);
            after_dot = false;
            continue;
        }

        // Numeric literals (decimal, hex 0x.., binary 0b.., floats)
        if b.is_ascii_digit()
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let start = i;
            i += 1;
            while i < n
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || (bytes[i] == b'.'
                        && i + 1 < n
                        && bytes[i + 1].is_ascii_digit()))
            {
                i += 1;
            }
            out[start..i].fill(TokenKind::Number);
            after_dot = false;
            continue;
        }

        // Identifiers, keywords, constants, types, functions, properties, macros
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let mut next_non_ws = i;
            while next_non_ws < n && bytes[next_non_ws] == b' ' {
                next_non_ws += 1;
            }
            let followed_by_paren = next_non_ws < n && bytes[next_non_ws] == b'(';
            let followed_by_bang = i < n && bytes[i] == b'!';

            if is_keyword(lang, word) {
                out[start..i].fill(TokenKind::Keyword);
                after_fn_kw = matches!(word, "fn" | "def" | "func" | "function" | "fun");
            } else if is_constant(lang, word) {
                out[start..i].fill(TokenKind::Constant);
                after_fn_kw = false;
            } else if lang == Lang::Rust && followed_by_bang {
                out[start..=i].fill(TokenKind::Macro);
                i += 1;
                after_fn_kw = false;
            } else if is_primitive_type(lang, word) {
                out[start..i].fill(TokenKind::Type);
                after_fn_kw = false;
            } else if after_fn_kw || followed_by_paren {
                out[start..i].fill(TokenKind::Function);
                after_fn_kw = false;
            } else if is_screaming_const(word) {
                out[start..i].fill(TokenKind::Constant);
                after_fn_kw = false;
            } else if is_pascal_type(word) {
                out[start..i].fill(TokenKind::Type);
                after_fn_kw = false;
            } else if after_dot {
                out[start..i].fill(TokenKind::Property);
                after_fn_kw = false;
            } else {
                after_fn_kw = false;
            }
            after_dot = false;
            continue;
        }

        // Multi-char & single-char operators
        if matches!(
            b,
            b'=' | b'!' | b'<' | b'>' | b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^'
                | b'?' | b':'
        ) {
            let is_colon_method = lang == Lang::Lua && b == b':';
            out[i] = TokenKind::Operator;
            after_dot = is_colon_method;
            i += 1;
            continue;
        }

        after_dot = b == b'.';
        i += 1;
    }

    out
}

fn lex_json_line(line: &str) -> Vec<TokenKind> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = vec![TokenKind::Normal; n];
    let mut i = 0usize;
    while i < n {
        let b = bytes[i];
        if b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            out[i..n].fill(TokenKind::Comment);
            break;
        }
        if b == b'"' {
            let start = i;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                let c = bytes[i];
                i += 1;
                if c == b'"' {
                    break;
                }
            }
            let mut j = i;
            while j < n && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let kind = if j < n && bytes[j] == b':' {
                TokenKind::Property
            } else {
                TokenKind::String
            };
            out[start..i].fill(kind);
            continue;
        }
        if b.is_ascii_digit() || (b == b'-' && i + 1 < n && bytes[i + 1].is_ascii_digit()) {
            let start = i;
            i += 1;
            while i < n
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'.'
                    || bytes[i] == b'+'
                    || bytes[i] == b'-')
            {
                i += 1;
            }
            out[start..i].fill(TokenKind::Number);
            continue;
        }
        if b.is_ascii_alphabetic() {
            let start = i;
            while i < n && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            if is_constant(Lang::Json, &line[start..i]) {
                out[start..i].fill(TokenKind::Constant);
            }
            continue;
        }
        i += 1;
    }
    out
}

fn lex_toml_line(line: &str, state: &mut LexState) -> Vec<TokenKind> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = vec![TokenKind::Normal; n];
    let mut i = 0usize;

    if let LexState::TripleString { quote } = *state {
        if let Some(end) = find_triple_close(bytes, 0, quote) {
            out[..end].fill(TokenKind::String);
            i = end;
            *state = LexState::Normal;
        } else {
            out[..n].fill(TokenKind::String);
            return out;
        }
    }

    // Skip leading whitespace
    while i < n && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= n {
        return out;
    }

    // Comment line
    if bytes[i] == b'#' {
        out[i..n].fill(TokenKind::Comment);
        return out;
    }

    // Section header `[table]` or `[[array]]`
    if bytes[i] == b'[' {
        let start = i;
        while i < n && bytes[i] != b'#' {
            i += 1;
        }
        out[start..i].fill(TokenKind::Heading);
        if i < n {
            out[i..n].fill(TokenKind::Comment);
        }
        return out;
    }

    // Key = value
    let mut seen_eq = false;
    while i < n {
        let b = bytes[i];
        if b == b'#' {
            out[i..n].fill(TokenKind::Comment);
            break;
        }
        if !seen_eq && b == b'=' {
            out[i] = TokenKind::Operator;
            seen_eq = true;
            i += 1;
            continue;
        }
        if (b == b'"' || b == b'\'') && i + 2 < n && bytes[i + 1] == b && bytes[i + 2] == b {
            let start = i;
            if let Some(end) = find_triple_close(bytes, i + 3, b) {
                out[start..end].fill(TokenKind::String);
                i = end;
            } else {
                out[start..n].fill(TokenKind::String);
                *state = LexState::TripleString { quote: b };
                return out;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i;
            i += 1;
            while i < n {
                if quote == b'"' && bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                let c = bytes[i];
                i += 1;
                if c == quote {
                    break;
                }
            }
            out[start..i].fill(if seen_eq {
                TokenKind::String
            } else {
                TokenKind::Property
            });
            continue;
        }
        if !seen_eq && (b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.') {
            let start = i;
            while i < n
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || bytes[i] == b'-'
                    || bytes[i] == b'.')
            {
                i += 1;
            }
            out[start..i].fill(TokenKind::Property);
            continue;
        }
        if seen_eq && b.is_ascii_digit() {
            let start = i;
            while i < n
                && (bytes[i].is_ascii_alphanumeric()
                    || matches!(bytes[i], b'_' | b'.' | b'-' | b':'))
            {
                i += 1;
            }
            out[start..i].fill(TokenKind::Number);
            continue;
        }
        if seen_eq && b.is_ascii_alphabetic() {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if is_constant(Lang::Toml, &line[start..i]) {
                out[start..i].fill(TokenKind::Constant);
            }
            continue;
        }
        i += 1;
    }
    out
}

fn lex_yaml_line(line: &str) -> Vec<TokenKind> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = vec![TokenKind::Normal; n];
    let mut i = 0usize;
    while i < n && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= n {
        return out;
    }
    if bytes[i] == b'#' {
        out[i..n].fill(TokenKind::Comment);
        return out;
    }
    if bytes[i] == b'-' && (i + 1 == n || bytes[i + 1] == b' ') {
        out[i] = TokenKind::Operator;
        i += 1;
        while i < n && bytes[i] == b' ' {
            i += 1;
        }
    }
    // Check for `key:`
    let key_start = i;
    let mut colon_pos = None;
    let mut j = i;
    while j < n {
        if bytes[j] == b'#' {
            break;
        }
        if bytes[j] == b':' && (j + 1 == n || bytes[j + 1] == b' ') {
            colon_pos = Some(j);
            break;
        }
        j += 1;
    }
    if let Some(cp) = colon_pos {
        out[key_start..cp].fill(TokenKind::Property);
        out[cp] = TokenKind::Operator;
        i = cp + 1;
    }
    while i < n {
        let b = bytes[i];
        if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            out[i..n].fill(TokenKind::Comment);
            break;
        }
        if b == b'"' || b == b'\'' {
            let q = b;
            let start = i;
            i += 1;
            while i < n {
                if q == b'"' && bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                let c = bytes[i];
                i += 1;
                if c == q {
                    break;
                }
            }
            out[start..i].fill(TokenKind::String);
            continue;
        }
        if b.is_ascii_digit() && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.' || bytes[i] == b'_') {
                i += 1;
            }
            out[start..i].fill(TokenKind::Number);
            continue;
        }
        if b.is_ascii_alphabetic() {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if is_constant(Lang::Yaml, &line[start..i]) {
                out[start..i].fill(TokenKind::Constant);
            }
            continue;
        }
        i += 1;
    }
    out
}

fn lex_html_css_line(line: &str, state: &mut LexState) -> Vec<TokenKind> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = vec![TokenKind::Normal; n];
    let mut i = 0usize;

    if *state == LexState::HtmlComment {
        if let Some(pos) = line.find("-->") {
            let end = pos + 3;
            out[..end].fill(TokenKind::Comment);
            i = end;
            *state = LexState::Normal;
        } else {
            out[..n].fill(TokenKind::Comment);
            return out;
        }
    }

    while i < n {
        let b = bytes[i];
        if bytes[i..].starts_with(b"<!--") {
            if let Some(rel) = line[i + 4..].find("-->") {
                let end = i + 4 + rel + 3;
                out[i..end].fill(TokenKind::Comment);
                i = end;
                continue;
            }
            out[i..n].fill(TokenKind::Comment);
            *state = LexState::HtmlComment;
            return out;
        }
        if b == b'<' {
            out[i] = TokenKind::Operator;
            i += 1;
            if i < n && bytes[i] == b'/' {
                out[i] = TokenKind::Operator;
                i += 1;
            }
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_') {
                i += 1;
            }
            out[start..i].fill(TokenKind::Keyword);
            continue;
        }
        if b == b'>' {
            out[i] = TokenKind::Operator;
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            let q = b;
            let start = i;
            i += 1;
            while i < n {
                let c = bytes[i];
                i += 1;
                if c == q {
                    break;
                }
            }
            out[start..i].fill(TokenKind::String);
            continue;
        }
        if b == b'#' && i + 1 < n && bytes[i + 1].is_ascii_hexdigit() {
            let start = i;
            i += 1;
            while i < n && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            out[start..i].fill(TokenKind::Number);
            continue;
        }
        i += 1;
    }
    out
}

fn lex_markdown_line(line: &str, state: &mut LexState) -> Vec<TokenKind> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = vec![TokenKind::Normal; n];
    let trimmed = line.trim_start();

    // Handle fenced code block open/close (` ``` ` or `~~~`).
    if let LexState::MdFence { lang, inner } = state {
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            out[..n].fill(TokenKind::Comment);
            *state = LexState::Normal;
            return out;
        }
        let embedded = *lang;
        if embedded == Lang::Plain {
            out[..n].fill(TokenKind::String);
            return out;
        }
        return lex_line(line, embedded, inner);
    }

    if let Some(rest) = trimmed
        .strip_prefix("```")
        .or_else(|| trimmed.strip_prefix("~~~"))
    {
        out[..n].fill(TokenKind::Comment);
        let lang_name = rest.split_whitespace().next().unwrap_or("");
        let embedded = Lang::from_name(lang_name);
        *state = LexState::MdFence {
            lang: embedded,
            inner: Box::new(LexState::Normal),
        };
        return out;
    }

    // Headings (`# ...`)
    if trimmed.starts_with('#') {
        out[..n].fill(TokenKind::Heading);
        return out;
    }

    // Blockquotes (`> ...`)
    if trimmed.starts_with('>') {
        out[..n].fill(TokenKind::Comment);
        return out;
    }

    // Inline code `` `...` ``, links `[text](url)`, list bullets
    let mut i = 0usize;
    while i < n && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < n && matches!(bytes[i], b'-' | b'*' | b'+') && (i + 1 == n || bytes[i + 1] == b' ') {
        out[i] = TokenKind::Operator;
        i += 1;
    }
    while i < n {
        if bytes[i] == b'`' {
            let start = i;
            i += 1;
            while i < n && bytes[i] != b'`' {
                i += 1;
            }
            if i < n {
                i += 1;
            }
            out[start..i].fill(TokenKind::String);
            continue;
        }
        if bytes[i] == b'[' {
            let start = i;
            if let Some(close_br) = line[i..].find("](") {
                let text_end = i + close_br + 1;
                out[start..text_end].fill(TokenKind::Function);
                if let Some(close_par) = line[text_end..].find(')') {
                    let url_end = text_end + close_par + 1;
                    out[text_end..url_end].fill(TokenKind::Comment);
                    i = url_end;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_multiline_nested_comments_raw_strings_and_semantic_tokens() {
        let lines = vec![
            "#[derive(Debug)]",
            "pub fn greet<'a>(name: &'a str, count: usize) -> bool {",
            "    /* outer /* nested */ still comment",
            "       closing comment */ let raw = r#\"hello",
            "    world\"#;",
            "    println!(\"{}\", MAX_LEN);",
            "    true",
            "}",
        ];
        let toks = highlight_document(&lines, Lang::Rust);
        assert_eq!(toks[0][0], TokenKind::Macro);
        // `pub` keyword, `greet` function, `'a` lifetime, `str` type
        assert_eq!(toks[1][0], TokenKind::Keyword);
        let greet_pos = lines[1].find("greet").unwrap();
        assert_eq!(toks[1][greet_pos], TokenKind::Function);
        let lt_pos = lines[1].find("'a").unwrap();
        assert_eq!(toks[1][lt_pos], TokenKind::Lifetime);
        let str_pos = lines[1].find("str").unwrap();
        assert_eq!(toks[1][str_pos], TokenKind::Type);
        // Nested block comment spans line 2 into line 3
        let c_start = lines[2].find("/*").unwrap();
        assert_eq!(toks[2][c_start], TokenKind::Comment);
        assert_eq!(toks[2][lines[2].len() - 1], TokenKind::Comment);
        assert_eq!(toks[3][8], TokenKind::Comment);
        // Multi-line raw string spans line 3 into line 4
        let raw_pos = lines[3].find("r#\"").unwrap();
        assert_eq!(toks[3][raw_pos], TokenKind::String);
        assert_eq!(toks[4][4], TokenKind::String);
        // Macro + SCREAMING_CONST
        let mac_pos = lines[5].find("println!").unwrap();
        assert_eq!(toks[5][mac_pos], TokenKind::Macro);
        let max_pos = lines[5].find("MAX_LEN").unwrap();
        assert_eq!(toks[5][max_pos], TokenKind::Constant);
    }

    #[test]
    fn lua_multiline_comments_and_markdown_fenced_rust() {
        let lua_lines = vec![
            "--[[ multi-line",
            "     comment ]]",
            "local function add(a, b) return a + b end",
        ];
        let lua_toks = highlight_document(&lua_lines, Lang::Lua);
        assert_eq!(lua_toks[0][0], TokenKind::Comment);
        assert_eq!(lua_toks[1][6], TokenKind::Comment);
        assert_eq!(lua_toks[2][0], TokenKind::Keyword);
        let fn_pos = lua_lines[2].find("add").unwrap();
        assert_eq!(lua_toks[2][fn_pos], TokenKind::Function);

        let md_lines = vec![
            "# Heading",
            "```rust",
            "pub fn demo() -> u32 { 42 }",
            "```",
        ];
        let md_toks = highlight_document(&md_lines, Lang::Markdown);
        assert_eq!(md_toks[0][0], TokenKind::Heading);
        assert_eq!(md_toks[1][0], TokenKind::Comment);
        // Embedded Rust inside Markdown fence!
        assert_eq!(md_toks[2][0], TokenKind::Keyword);
        let demo_pos = md_lines[2].find("demo").unwrap();
        assert_eq!(md_toks[2][demo_pos], TokenKind::Function);
        let num_pos = md_lines[2].find("42").unwrap();
        assert_eq!(md_toks[2][num_pos], TokenKind::Number);
    }

    #[test]
    fn json_and_toml_properties() {
        let json = vec![r#"  "name": "diffbandit", "count": 42, "ok": true"#];
        let jtoks = highlight_document(&json, Lang::Json);
        assert_eq!(jtoks[0][2], TokenKind::Property);
        let val_pos = json[0].find("\"diffbandit\"").unwrap();
        assert_eq!(jtoks[0][val_pos], TokenKind::String);
        let num_pos = json[0].find("42").unwrap();
        assert_eq!(jtoks[0][num_pos], TokenKind::Number);

        let toml = vec!["[package]", "name = \"diffbandit\"", "edition = \"2021\""];
        let ttoks = highlight_document(&toml, Lang::Toml);
        assert_eq!(ttoks[0][0], TokenKind::Heading);
        assert_eq!(ttoks[1][0], TokenKind::Property);
        let tv_pos = toml[1].find("\"diffbandit\"").unwrap();
        assert_eq!(ttoks[1][tv_pos], TokenKind::String);
    }

    #[test]
    fn html_css_and_all_languages_handle_non_ascii_utf8() {
        let html = vec![
            "<p>a ≤ b</p>",
            "<div>café 中文 🎉 <!-- 注释 ≤ --> #ff00aa</div>",
            "<!-- multi-line ≤",
            "     中文 --> <span>ok</span>",
            ".btn::after { content: '→'; color: #123abc; /* ≤ */ }",
        ];
        let toks = highlight_document(&html, Lang::HtmlCss);
        assert_eq!(toks[0].len(), html[0].len());
        assert_eq!(toks[0][0], TokenKind::Operator); // '<'
        assert_eq!(toks[0][1], TokenKind::Keyword); // 'p'
        let c_pos = html[1].find("<!--").unwrap();
        assert_eq!(toks[1][c_pos], TokenKind::Comment);
        let hex_pos = html[1].find("#ff00aa").unwrap();
        assert_eq!(toks[1][hex_pos], TokenKind::Number);
        assert_eq!(toks[2][0], TokenKind::Comment);
        let span_pos = html[3].find("span").unwrap();
        assert_eq!(toks[3][span_pos], TokenKind::Keyword);

        // Sweep every language grammar with 2-, 3-, and 4-byte UTF-8 characters.
        let sample = vec![
            "café a ≤ b 中文 🎉",
            "foo = \"café ≤ 中文 🎉\" # 注释",
            "[link ≤](https://example.com/中文) `code ≤`",
            "<tag attr=\"≤\">a ≤ b <!-- ≤ --> #abc</tag>",
        ];
        for lang in [
            Lang::Rust,
            Lang::Lua,
            Lang::JsTs,
            Lang::Python,
            Lang::Go,
            Lang::CCpp,
            Lang::JavaKotlin,
            Lang::Shell,
            Lang::Json,
            Lang::Toml,
            Lang::Yaml,
            Lang::Markdown,
            Lang::HtmlCss,
            Lang::Sql,
            Lang::Plain,
        ] {
            let out = highlight_document(&sample, lang);
            assert_eq!(out.len(), sample.len());
            for (line, line_toks) in sample.iter().zip(out.iter()) {
                assert_eq!(line_toks.len(), line.len());
            }
        }
    }
}
