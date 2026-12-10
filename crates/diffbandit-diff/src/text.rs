//! Text decoding, encoding, line-ending detection, and 1-based line-range helpers.
//!
//! Mirrors `lua/diffbandit/util/text.lua` so decoded lines match Vim's buffer
//! model (`'endofline'`, `'fileformat'`, `'bomb'`).

/// UTF-8 Byte Order Mark (`\u{FEFF}`).
pub const UTF8_BOM: &str = "\u{FEFF}";

/// Detected line-ending convention of a decoded file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineEnding {
    Lf,
    Crlf,
    Mixed,
}

/// Serialization metadata preserved across `decode` / `encode` round-trips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextFormat {
    /// Whether the last line ended with a newline terminator.
    pub eol: bool,
    /// Detected line ending (`None` when no line was terminated).
    pub line_ending: Option<LineEnding>,
    /// Whether the raw text began with a UTF-8 BOM.
    pub bom: bool,
}

impl Default for TextFormat {
    fn default() -> Self {
        Self {
            eol: true,
            line_ending: None,
            bom: false,
        }
    }
}

/// Join lines with `\n` and a trailing `\n` (empty slice -> `""`).
pub fn to_text<S: AsRef<str>>(lines: &[S]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let total: usize = lines.iter().map(|l| l.as_ref().len() + 1).sum();
    let mut out = String::with_capacity(total);
    for l in lines {
        out.push_str(l.as_ref());
        out.push('\n');
    }
    out
}

/// Split raw text on `\n`, dropping a single trailing empty element produced by
/// a terminating newline.
pub fn split_lines(value: &str) -> Vec<String> {
    if value.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String> = value.split('\n').map(String::from).collect();
    if lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines
}

/// Decode raw text into lines plus the format needed to write them back
/// byte-for-byte.
///
/// CRs are stripped only when every terminated line ends in CRLF (matching
/// Vim's `'fileformat'=dos` rule); mixed-ending files retain their CRs.
pub fn decode(value: &str) -> (Vec<String>, TextFormat) {
    if value.is_empty() {
        return (Vec::new(), TextFormat::default());
    }
    let (bom, rest) = match value.strip_prefix(UTF8_BOM) {
        Some(stripped) => (true, stripped),
        None => (false, value),
    };
    if rest.is_empty() {
        return (
            Vec::new(),
            TextFormat {
                eol: true,
                line_ending: None,
                bom,
            },
        );
    }

    let mut lines: Vec<String> = rest.split('\n').map(String::from).collect();
    let eol = lines.last().is_some_and(|l| l.is_empty());
    if eol {
        lines.pop();
    }

    let terminated = if eol {
        lines.len()
    } else {
        lines.len().saturating_sub(1)
    };
    let mut crlf = 0;
    for line in lines.iter().take(terminated) {
        if line.ends_with('\r') {
            crlf += 1;
        }
    }

    let line_ending = if terminated == 0 {
        None
    } else if crlf == terminated {
        for line in lines.iter_mut().take(terminated) {
            line.pop();
        }
        Some(LineEnding::Crlf)
    } else if crlf == 0 {
        Some(LineEnding::Lf)
    } else {
        Some(LineEnding::Mixed)
    };

    (
        lines,
        TextFormat {
            eol,
            line_ending,
            bom,
        },
    )
}

/// Inverse of [`decode`]: re-encode lines with the requested [`TextFormat`].
pub fn encode<S: AsRef<str>>(lines: &[S], format: TextFormat) -> String {
    let prefix = if format.bom { UTF8_BOM } else { "" };
    if lines.is_empty() {
        return prefix.to_string();
    }
    let sep = if format.line_ending == Some(LineEnding::Crlf) {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = String::from(prefix);
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        out.push_str(line.as_ref());
    }
    if format.eol {
        out.push_str(sep);
    }
    out
}

/// Whether a 1-based hunk range `(start, count)` reaches the end of a side
/// with `total` lines (an empty range sits in the gap after line `start`).
#[inline]
pub fn reaches_end(start: usize, count: usize, total: usize) -> bool {
    if count > 0 {
        start + count > total
    } else {
        start >= total
    }
}

/// Copy `count` lines starting at 1-based line `start`.
pub fn copy_range<S: AsRef<str>>(lines: &[S], start: usize, count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let mut result = Vec::with_capacity(count);
    for idx in start..(start + count) {
        let s = if idx >= 1 && idx <= lines.len() {
            lines[idx - 1].as_ref()
        } else {
            ""
        };
        result.push(s.to_string());
    }
    result
}

/// Replace `count` lines starting at 1-based `start` (when `count == 0`,
/// insert after line `start`) with `replacement`.
pub fn replace_range<S1: AsRef<str>, S2: AsRef<str>>(
    lines: &[S1],
    start: usize,
    count: usize,
    replacement: &[S2],
) -> Vec<String> {
    let insert_at = if count == 0 { start + 1 } else { start }.max(1);
    let resume_at = if count == 0 { insert_at } else { start + count }.max(1);

    let prefix_len = (insert_at - 1).min(lines.len());
    let suffix_start = (resume_at - 1).min(lines.len());

    let mut result =
        Vec::with_capacity(prefix_len + replacement.len() + lines.len() - suffix_start);
    for line in &lines[..prefix_len] {
        result.push(line.as_ref().to_string());
    }
    for line in replacement {
        result.push(line.as_ref().to_string());
    }
    for line in &lines[suffix_start..] {
        result.push(line.as_ref().to_string());
    }
    result
}
