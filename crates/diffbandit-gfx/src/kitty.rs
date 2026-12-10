//! Kitty Graphics Protocol encoders, Unicode placeholders, tmux DCS
//! passthrough, and DEC 2026 synchronized output framing.
//!
//! Reference: <https://sw.kovidgoyal.net/kitty/graphics-protocol/>
//! Mirrors `lua/diffbandit/kitty/protocol.lua` and `lua/diffbandit/kitty/tmux.lua`.

use std::fmt::Write;

use crate::color::Rgb;

/// Unicode placeholder character (`U+10EEEE`) for virtual Kitty image placements.
pub const PLACEHOLDER: char = '\u{10EEEE}';

/// Base64 chunk limit for direct Kitty transmission (`<= 4096` per spec).
pub const CHUNK_SIZE: usize = 4096;

/// Primary Device Attributes request (probe sentinel).
pub const DA1: &str = "\x1b[c";

/// Begin DEC 2026 synchronized update (atomic tear-free terminal frame).
pub const SYNC_START: &str = "\x1b[?2026h";

/// End DEC 2026 synchronized update.
pub const SYNC_END: &str = "\x1b[?2026l";

/// 297 row/column diacritic codepoints from `kitty/gen/rowcolumn-diacritics.txt`.
pub const DIACRITICS: [u32; 297] = [
    0x0305, 0x030D, 0x030E, 0x0310, 0x0312, 0x033D, 0x033E, 0x033F, 0x0346, 0x034A, 0x034B, 0x034C,
    0x0350, 0x0351, 0x0352, 0x0357, 0x035B, 0x0363, 0x0364, 0x0365, 0x0366, 0x0367, 0x0368, 0x0369,
    0x036A, 0x036B, 0x036C, 0x036D, 0x036E, 0x036F, 0x0483, 0x0484, 0x0485, 0x0486, 0x0487, 0x0592,
    0x0593, 0x0594, 0x0595, 0x0597, 0x0598, 0x0599, 0x059C, 0x059D, 0x059E, 0x059F, 0x05A0, 0x05A1,
    0x05A8, 0x05A9, 0x05AB, 0x05AC, 0x05AF, 0x05C4, 0x0610, 0x0611, 0x0612, 0x0613, 0x0614, 0x0615,
    0x0616, 0x0617, 0x0657, 0x0658, 0x0659, 0x065A, 0x065B, 0x065D, 0x065E, 0x06D6, 0x06D7, 0x06D8,
    0x06D9, 0x06DA, 0x06DB, 0x06DC, 0x06DF, 0x06E0, 0x06E1, 0x06E2, 0x06E4, 0x06E7, 0x06E8, 0x06EB,
    0x06EC, 0x0730, 0x0732, 0x0733, 0x0735, 0x0736, 0x073A, 0x073D, 0x073F, 0x0740, 0x0741, 0x0743,
    0x0745, 0x0747, 0x0749, 0x074A, 0x07EB, 0x07EC, 0x07ED, 0x07EE, 0x07EF, 0x07F0, 0x07F1, 0x07F3,
    0x0816, 0x0817, 0x0818, 0x0819, 0x081B, 0x081C, 0x081D, 0x081E, 0x081F, 0x0820, 0x0821, 0x0822,
    0x0823, 0x0825, 0x0826, 0x0827, 0x0829, 0x082A, 0x082B, 0x082C, 0x082D, 0x0951, 0x0953, 0x0954,
    0x0F82, 0x0F83, 0x0F86, 0x0F87, 0x135D, 0x135E, 0x135F, 0x17DD, 0x193A, 0x1A17, 0x1A75, 0x1A76,
    0x1A77, 0x1A78, 0x1A79, 0x1A7A, 0x1A7B, 0x1A7C, 0x1B6B, 0x1B6D, 0x1B6E, 0x1B6F, 0x1B70, 0x1B71,
    0x1B72, 0x1B73, 0x1CD0, 0x1CD1, 0x1CD2, 0x1CDA, 0x1CDB, 0x1CE0, 0x1DC0, 0x1DC1, 0x1DC3, 0x1DC4,
    0x1DC5, 0x1DC6, 0x1DC7, 0x1DC8, 0x1DC9, 0x1DCB, 0x1DCC, 0x1DD1, 0x1DD2, 0x1DD3, 0x1DD4, 0x1DD5,
    0x1DD6, 0x1DD7, 0x1DD8, 0x1DD9, 0x1DDA, 0x1DDB, 0x1DDC, 0x1DDD, 0x1DDE, 0x1DDF, 0x1DE0, 0x1DE1,
    0x1DE2, 0x1DE3, 0x1DE4, 0x1DE5, 0x1DE6, 0x1DFE, 0x20D0, 0x20D1, 0x20D4, 0x20D5, 0x20D6, 0x20D7,
    0x20DB, 0x20DC, 0x20E1, 0x20E7, 0x20E9, 0x20F0, 0x2CEF, 0x2CF0, 0x2CF1, 0x2DE0, 0x2DE1, 0x2DE2,
    0x2DE3, 0x2DE4, 0x2DE5, 0x2DE6, 0x2DE7, 0x2DE8, 0x2DE9, 0x2DEA, 0x2DEB, 0x2DEC, 0x2DED, 0x2DEE,
    0x2DEF, 0x2DF0, 0x2DF1, 0x2DF2, 0x2DF3, 0x2DF4, 0x2DF5, 0x2DF6, 0x2DF7, 0x2DF8, 0x2DF9, 0x2DFA,
    0x2DFB, 0x2DFC, 0x2DFD, 0x2DFE, 0x2DFF, 0xA66F, 0xA67C, 0xA67D, 0xA6F0, 0xA6F1, 0xA8E0, 0xA8E1,
    0xA8E2, 0xA8E3, 0xA8E4, 0xA8E5, 0xA8E6, 0xA8E7, 0xA8E8, 0xA8E9, 0xA8EA, 0xA8EB, 0xA8EC, 0xA8ED,
    0xA8EE, 0xA8EF, 0xA8F0, 0xA8F1, 0xAAB0, 0xAAB2, 0xAAB3, 0xAAB7, 0xAAB8, 0xAABE, 0xAABF, 0xAAC1,
    0xFE20, 0xFE21, 0xFE22, 0xFE23, 0xFE24, 0xFE25, 0xFE26, 0x10A0F, 0x10A38, 0x1D185, 0x1D186,
    0x1D187, 0x1D188, 0x1D189, 0x1D1AA, 0x1D1AB, 0x1D1AC, 0x1D1AD, 0x1D242, 0x1D243, 0x1D244,
];

/// Largest 0-based row or column index addressable by a Unicode placeholder.
pub const MAX_INDEX: usize = DIACRITICS.len() - 1;

/// One placeholder cell addressing image `(row, col)` (0-based).
///
/// Always carries both row and column diacritics so partial redraws never
/// lose alignment.
pub fn placeholder(row: usize, col: usize) -> Option<String> {
    let r = char::from_u32(*DIACRITICS.get(row)?)?;
    let c = char::from_u32(*DIACRITICS.get(col)?)?;
    let mut s = String::with_capacity(12);
    s.push(PLACEHOLDER);
    s.push(r);
    s.push(c);
    Some(s)
}

/// `count` consecutive placeholder cells on image `row` starting at `col_start`.
pub fn placeholder_run(row: usize, col_start: usize, count: usize) -> Option<String> {
    let r = char::from_u32(*DIACRITICS.get(row)?)?;
    let mut out = String::with_capacity(count * 12);
    for i in 0..count {
        let c = char::from_u32(*DIACRITICS.get(col_start + i)?)?;
        out.push(PLACEHOLDER);
        out.push(r);
        out.push(c);
    }
    Some(out)
}

/// Convert a 24-bit Kitty image ID into the RGB foreground color that selects it.
#[inline]
pub const fn id_to_rgb(id: u32) -> Rgb {
    Rgb::from_hex(id & 0x00ff_ffff)
}

/// Format a 24-bit Kitty image ID as `#rrggbb`.
pub fn id_to_hex(id: u32) -> String {
    id_to_rgb(id).to_hex_string()
}

/// True-color foreground ANSI SGR sequence (`\x1b[38;2;r;g;bm`) selecting a
/// Kitty image ID for subsequent Unicode placeholder cells.
pub fn id_fg_sgr(id: u32) -> String {
    let c = id_to_rgb(id);
    format!("\x1b[38;2;{};{};{}m", c.r, c.g, c.b)
}

/// Standard RFC 4648 base64 encoder.
pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let v = (a << 16) | (b << 8) | c;
        out.push(TABLE[((v >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((v >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((v >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(v & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Kitty transmission medium.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Medium<'a> {
    /// Direct chunked base64 transmission (`t=d`, works over SSH & remote).
    Direct(&'a [u8]),
    /// Temp-file path transmission (`t=t`, fastest on local terminals).
    TempFile(&'a str),
}

/// Options for [`transmit_virtual`].
#[derive(Debug, Clone, Copy)]
pub struct TransmitOptions<'a> {
    pub id: u32,
    pub width_px: u32,
    pub height_px: u32,
    pub cols: u32,
    pub rows: u32,
    pub medium: Medium<'a>,
    /// True when the payload/file is zlib-compressed (`o=z`).
    pub compressed: bool,
    /// Quietness level (`0..=2`, default `2` suppresses all replies).
    pub quiet: u8,
    /// Max base64 payload bytes per chunk (default [`CHUNK_SIZE`] = 4096).
    pub chunk_size: usize,
}

impl<'a> TransmitOptions<'a> {
    pub fn direct(
        id: u32,
        width_px: u32,
        height_px: u32,
        cols: u32,
        rows: u32,
        data: &'a [u8],
        compressed: bool,
    ) -> Self {
        Self {
            id,
            width_px,
            height_px,
            cols,
            rows,
            medium: Medium::Direct(data),
            compressed,
            quiet: 2,
            chunk_size: CHUNK_SIZE,
        }
    }
}

/// Transmit RGBA (`f=32`) pixels and create a virtual placement (`U=1`) in one
/// command. Returns escape-sequence chunks in send order.
pub fn transmit_virtual(opts: &TransmitOptions<'_>) -> Vec<String> {
    let mut header = String::with_capacity(64);
    let _ = write!(header, "a=T,U=1,f=32");
    if opts.compressed {
        header.push_str(",o=z");
    }
    let _ = write!(
        header,
        ",i={},s={},v={},c={},r={}",
        opts.id, opts.width_px, opts.height_px, opts.cols, opts.rows
    );
    if matches!(opts.medium, Medium::TempFile(_)) {
        header.push_str(",t=t");
    }
    let _ = write!(header, ",q={}", opts.quiet);

    match opts.medium {
        Medium::TempFile(path) => {
            vec![format!("\x1b_G{};{}\x1b\\", header, base64_encode(path.as_bytes()))]
        }
        Medium::Direct(data) => {
            let payload = base64_encode(data);
            let chunk_size = opts.chunk_size.max(64);
            if payload.len() <= chunk_size {
                return vec![format!("\x1b_G{};{}\x1b\\", header, payload)];
            }
            let bytes = payload.as_bytes();
            let mut out = Vec::with_capacity(bytes.len().div_ceil(chunk_size));
            let mut pos = 0;
            let mut first = true;
            while pos < bytes.len() {
                let end = (pos + chunk_size).min(bytes.len());
                let more = u8::from(end < bytes.len());
                let piece = &payload[pos..end];
                if first {
                    out.push(format!("\x1b_G{},m={};{}\x1b\\", header, more, piece));
                    first = false;
                } else {
                    out.push(format!(
                        "\x1b_Gm={},q={};{}\x1b\\",
                        more, opts.quiet, piece
                    ));
                }
                pos = end;
            }
            out
        }
    }
}

/// Capability query for Kitty graphics + Unicode placeholders (`U=1`).
pub fn query(id: u32, temp_file_path: Option<&str>) -> String {
    match temp_file_path {
        Some(path) => format!(
            "\x1b_Gi={},s=1,v=1,a=q,U=1,t=t,f=24;{}\x1b\\",
            id,
            base64_encode(path.as_bytes())
        ),
        None => format!("\x1b_Gi={},s=1,v=1,a=q,U=1,t=d,f=24;AAAA\x1b\\", id),
    }
}

/// Delete an image and free its terminal memory (`a=d,d=I`).
pub fn delete(id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", id)
}

/// Parsed Kitty graphics reply (`\x1b_Gi=31;OK\x1b\\`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KittyResponse {
    pub id: Option<u32>,
    pub ok: bool,
    pub message: String,
}

/// Parse a Kitty graphics reply sequence (with or without ESC framing).
pub fn parse_response(seq: &str) -> Option<KittyResponse> {
    let body_start = seq.find("_G")? + 2;
    let rest = &seq[body_start..];
    let body = match rest.find('\x1b') {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    let (keys, message) = body.split_once(';')?;
    let id = keys
        .split(',')
        .find_map(|kv| kv.strip_prefix("i=")?.parse::<u32>().ok());
    Some(KittyResponse {
        id,
        ok: message == "OK",
        message: message.to_string(),
    })
}

/// True when `seq` contains a Primary Device Attributes reply (`CSI ? ... c`).
pub fn is_da1(seq: &str) -> bool {
    let Some(pos) = seq.find("[?") else {
        return false;
    };
    let rest = &seq[pos + 2..];
    let mut saw_digit = false;
    for b in rest.bytes() {
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if b == b';' {
            continue;
        } else if b == b'c' {
            return saw_digit;
        } else {
            return false;
        }
    }
    false
}

/// Wrap one escape sequence for tmux DCS passthrough (`allow-passthrough on/all`).
pub fn wrap_tmux_passthrough(seq: &str) -> String {
    let mut out = String::with_capacity(seq.len() + 16);
    out.push_str("\x1bPtmux;");
    for ch in seq.chars() {
        if ch == '\x1b' {
            out.push('\x1b');
        }
        out.push(ch);
    }
    out.push_str("\x1b\\");
    out
}

/// Wrap each command chunk separately for tmux passthrough and concatenate.
pub fn wrap_tmux_all(commands: &[String]) -> String {
    let mut out = String::new();
    for cmd in commands {
        out.push_str(&wrap_tmux_passthrough(cmd));
    }
    out
}
