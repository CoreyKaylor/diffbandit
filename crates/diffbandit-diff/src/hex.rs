//! Binary file detection and canonical side-by-side hex dump formatting.
//!
//! Matches `diffbandit.nvim`'s `lua/diffbandit/util/hex.lua` so both the
//! standalone native TUI and the LuaJIT FFI fast path produce byte-for-byte
//! identical hex views and offset gutters.

use std::fmt::Write as _;

/// Default number of bytes rendered per hex row.
pub const DEFAULT_BYTES_PER_ROW: usize = 16;

/// Default maximum bytes rendered before emitting a truncation notice.
pub const DEFAULT_MAX_BYTES: usize = 65_536;

/// Prefix sample window inspected for non-text control-byte density.
pub const BINARY_SAMPLE_LIMIT: usize = 8_192;

/// Options controlling [`dump`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HexOptions {
    /// Bytes rendered per row (defaults to `16`; `0` is treated as `16`).
    pub bytes_per_row: usize,
    /// Optional cap on visible bytes (`None` or `Some(0)` means unlimited).
    pub max_bytes: Option<usize>,
    /// Optional total byte count override when only a prefix was read from disk.
    pub total_bytes: Option<usize>,
    /// Append the `|ASCII|` preview column on each row (default `true`).
    pub show_ascii: bool,
    /// Populate uppercase hex byte-offset labels for the gutter (default `true`).
    pub show_offsets: bool,
}

impl Default for HexOptions {
    fn default() -> Self {
        Self {
            bytes_per_row: DEFAULT_BYTES_PER_ROW,
            max_bytes: Some(DEFAULT_MAX_BYTES),
            total_bytes: None,
            show_ascii: true,
            show_offsets: true,
        }
    }
}

/// Formatted hex dump ready for side-by-side diffing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexDump {
    pub lines: Vec<String>,
    pub text: String,
    pub display_numbers: Vec<String>,
    pub display_number_width: usize,
    pub total_bytes: usize,
    pub visible_bytes: usize,
    pub truncated: bool,
}

#[inline]
const fn is_control_byte(byte: u8) -> bool {
    byte < 32 && byte != 9 && byte != 10 && byte != 12 && byte != 13
}

#[inline]
const fn printable_ascii(byte: u8) -> char {
    if byte >= 32 && byte <= 126 {
        byte as char
    } else {
        '.'
    }
}

/// Return `true` if `bytes` looks like binary content rather than text:
/// contains any NUL byte, or more than 30% non-whitespace control bytes in the
/// first 8 KiB.
pub fn is_binary(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    if bytes.contains(&0) {
        return true;
    }
    let limit = bytes.len().min(BINARY_SAMPLE_LIMIT);
    let control = bytes[..limit]
        .iter()
        .filter(|&&b| is_control_byte(b))
        .count();
    (control as f64 / limit as f64) > 0.30
}

fn offset_width(total_bytes: usize) -> usize {
    let highest = total_bytes.saturating_sub(1);
    let mut digits = 1usize;
    let mut n = highest >> 4;
    while n > 0 {
        digits += 1;
        n >>= 4;
    }
    digits.max(8)
}

/// Format raw bytes into canonical uppercase hex lines + optional ASCII column
/// and offset labels.
pub fn dump(bytes: &[u8], opts: HexOptions) -> HexDump {
    let bytes_per_row = if opts.bytes_per_row == 0 {
        DEFAULT_BYTES_PER_ROW
    } else {
        opts.bytes_per_row
    };

    let raw_len = bytes.len();
    let total = raw_len.max(opts.total_bytes.unwrap_or(raw_len));
    let mut visible = raw_len;
    let mut truncated = total > raw_len;
    if let Some(max_b) = opts.max_bytes {
        if max_b > 0 && total > max_b {
            visible = raw_len.min(max_b);
            truncated = true;
        }
    }

    let width = offset_width(total);
    let est_rows = if total == 0 {
        1
    } else {
        visible.div_ceil(bytes_per_row) + usize::from(truncated)
    };
    let mut lines = Vec::with_capacity(est_rows);
    let mut display_numbers = if opts.show_offsets {
        Vec::with_capacity(est_rows)
    } else {
        Vec::new()
    };

    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut offset = 0usize;
    let row_cap = bytes_per_row * 3 + if opts.show_ascii { bytes_per_row + 4 } else { 0 };

    while offset < visible {
        let row_len = bytes_per_row.min(visible - offset);
        let mut line = String::with_capacity(row_cap);
        for i in 0..bytes_per_row {
            if i > 0 {
                line.push(' ');
            }
            if i < row_len {
                let b = bytes[offset + i];
                line.push(HEX[(b >> 4) as usize] as char);
                line.push(HEX[(b & 0x0f) as usize] as char);
            } else {
                line.push_str("  ");
            }
        }

        if opts.show_ascii {
            line.push_str("  |");
            for i in 0..bytes_per_row {
                if i < row_len {
                    line.push(printable_ascii(bytes[offset + i]));
                } else {
                    line.push(' ');
                }
            }
            line.push('|');
        }

        lines.push(line);
        if opts.show_offsets {
            let mut off_str = String::with_capacity(width);
            let _ = write!(&mut off_str, "{offset:0width$X}");
            display_numbers.push(off_str);
        }
        offset += bytes_per_row;
    }

    if total == 0 {
        lines.push(String::new());
        if opts.show_offsets {
            display_numbers.push(" ".repeat(width));
        }
    }

    if truncated {
        lines.push(format!(
            "[DiffBandit: hex view truncated at {visible} of {total} bytes]"
        ));
        if opts.show_offsets {
            display_numbers.push(" ".repeat(width));
        }
    }

    let text = if lines.is_empty() {
        String::new()
    } else {
        let mut s = lines.join("\n");
        s.push('\n');
        s
    };

    HexDump {
        lines,
        text,
        display_numbers,
        display_number_width: if opts.show_offsets { width } else { 0 },
        total_bytes: total,
        visible_bytes: visible,
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_detection_matches_lua_rules() {
        assert!(!is_binary(b""));
        assert!(!is_binary(b"hello world\n\t\r\n"));
        assert!(is_binary(b"abc\0def"));
        // 4 control bytes out of 10 = 40% > 30% -> binary
        assert!(is_binary(&[1, 2, 3, 4, b'a', b'b', b'c', b'd', b'e', b'f']));
        // 3 control bytes out of 10 = 30% (not > 30%) -> text
        assert!(!is_binary(&[1, 2, 3, b'a', b'b', b'c', b'd', b'e', b'f', b'g']));
    }

    #[test]
    fn dump_formats_hex_ascii_and_offsets() {
        let res = dump(b"Hi!\0\x7f", HexOptions::default());
        assert_eq!(res.lines.len(), 1);
        assert_eq!(
            res.lines[0],
            "48 69 21 00 7F                                   |Hi!..           |"
        );
        assert_eq!(res.display_numbers, vec!["00000000"]);
        assert_eq!(res.display_number_width, 8);
        assert_eq!(res.total_bytes, 5);
        assert_eq!(res.visible_bytes, 5);
        assert!(!res.truncated);
    }

    #[test]
    fn dump_empty_and_truncation() {
        let empty = dump(b"", HexOptions::default());
        assert_eq!(empty.lines, vec![""]);
        assert_eq!(empty.display_numbers, vec!["        "]);
        assert!(!empty.truncated);

        let big = vec![0xABu8; 40];
        let trunc = dump(
            &big,
            HexOptions {
                bytes_per_row: 8,
                max_bytes: Some(16),
                ..HexOptions::default()
            },
        );
        assert!(trunc.truncated);
        assert_eq!(trunc.visible_bytes, 16);
        assert_eq!(trunc.total_bytes, 40);
        assert_eq!(trunc.lines.len(), 3);
        assert_eq!(trunc.display_numbers, vec!["00000000", "00000008", "        "]);
        assert_eq!(
            trunc.lines[2],
            "[DiffBandit: hex view truncated at 16 of 40 bytes]"
        );
    }
}
