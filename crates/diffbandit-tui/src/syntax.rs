//! Lightweight, zero-dependency syntax tokenizer for crisp code readability
//! inside diff panes (designed behind a simple per-line API so tree-sitter can
//! drop in cleanly later).

use diffbandit_gfx::Rgb;

use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Rust,
    Lua,
    Script, // JS/TS/Go/Java/Kotlin/C/C++
    Python,
    TomlYaml,
    Plain,
}

impl Lang {
    pub fn from_path(path: &str) -> Self {
        let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Self::Rust,
            "lua" => Self::Lua,
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "go" | "java" | "kt" | "kts" | "c"
            | "h" | "cc" | "cpp" | "hpp" | "zig" | "swift" | "cs" => Self::Script,
            "py" | "sh" | "bash" | "zsh" | "rb" => Self::Python,
            "toml" | "yaml" | "yml" | "json" | "ini" => Self::TomlYaml,
            _ => Self::Plain,
        }
    }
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
                | "Self"
                | "super"
                | "crate"
                | "unsafe"
                | "extern"
                | "as"
                | "true"
                | "false"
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
                | "and"
                | "or"
                | "not"
                | "nil"
                | "true"
                | "false"
        ),
        Lang::Script => matches!(
            word,
            "fn" | "func"
                | "function"
                | "let"
                | "const"
                | "var"
                | "val"
                | "if"
                | "else"
                | "for"
                | "while"
                | "switch"
                | "case"
                | "default"
                | "return"
                | "break"
                | "continue"
                | "import"
                | "export"
                | "from"
                | "package"
                | "class"
                | "interface"
                | "struct"
                | "enum"
                | "type"
                | "public"
                | "private"
                | "protected"
                | "static"
                | "async"
                | "await"
                | "new"
                | "try"
                | "catch"
                | "throw"
                | "true"
                | "false"
                | "null"
                | "nil"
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
                | "True"
                | "False"
                | "None"
        ),
        Lang::TomlYaml => matches!(word, "true" | "false" | "null"),
        Lang::Plain => false,
    }
}

/// Return per-byte foreground color for `line` (same length as `line.len()`).
pub fn highlight_line(line: &str, lang: Lang, theme: &Theme) -> Vec<Rgb> {
    let bytes = line.as_bytes();
    let mut colors = vec![theme.fg; bytes.len()];
    if lang == Lang::Plain || bytes.is_empty() {
        return colors;
    }

    let mut i = 0usize;
    let n = bytes.len();
    while i < n {
        let b = bytes[i];

        // Line comments
        let is_line_comment = match lang {
            Lang::Lua => b == b'-' && i + 1 < n && bytes[i + 1] == b'-',
            Lang::Python | Lang::TomlYaml => b == b'#',
            Lang::Rust | Lang::Script => b == b'/' && i + 1 < n && bytes[i + 1] == b'/',
            Lang::Plain => false,
        };
        if is_line_comment {
            colors[i..n].fill(theme.syn_comment);
            break;
        }

        // Strings ("..." or '...')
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
            colors[start..i].fill(theme.syn_string);
            continue;
        }

        // Rust attributes / macros (#[...])
        if lang == Lang::Rust && b == b'#' && i + 1 < n && bytes[i + 1] == b'[' {
            let start = i;
            while i < n && bytes[i] != b']' {
                i += 1;
            }
            if i < n {
                i += 1;
            }
            colors[start..i].fill(theme.syn_macro);
            continue;
        }

        // Numbers
        if b.is_ascii_digit() && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let start = i;
            while i < n
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || bytes[i] == b'.')
            {
                i += 1;
            }
            colors[start..i].fill(theme.syn_number);
            continue;
        }

        // Identifiers / keywords / PascalCase types / Rust macros!
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            if is_keyword(lang, word) {
                colors[start..i].fill(theme.syn_keyword);
            } else if lang == Lang::Rust && i < n && bytes[i] == b'!' {
                colors[start..=i].fill(theme.syn_macro);
                i += 1;
            } else if word.len() > 1
                && b.is_ascii_uppercase()
                && word.bytes().any(|c| c.is_ascii_lowercase())
            {
                colors[start..i].fill(theme.syn_type);
            }
            continue;
        }

        i += 1;
    }

    colors
}
