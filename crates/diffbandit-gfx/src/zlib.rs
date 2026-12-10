//! Pure-Rust RFC 1950/1951 zlib compressor (LZ77 + fixed Huffman) and minimal
//! RGBA PNG encoder — zero external dependencies.

use crate::raster::RgbaImage;

const ADLER_MOD: u32 = 65_521;

/// Compute RFC 1950 Adler-32 checksum.
pub fn adler32(data: &[u8]) -> u32 {
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for chunk in data.chunks(5552) {
        for &b in chunk {
            s1 += b as u32;
            s2 += s1;
        }
        s1 %= ADLER_MOD;
        s2 %= ADLER_MOD;
    }
    (s2 << 16) | s1
}

/// Compute ISO 3309 / PNG CRC-32 checksum.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

struct BitWriter {
    out: Vec<u8>,
    buf: u64,
    bits: u32,
}

impl BitWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, value: u32, count: u32) {
        self.buf |= (value as u64) << self.bits;
        self.bits += count;
        while self.bits >= 8 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    #[inline]
    fn write_huffman(&mut self, code: u32, count: u32) {
        // Huffman codes are transmitted MSB-first in RFC 1951.
        let rev = (code.reverse_bits()) >> (32 - count);
        self.write_bits(rev, count);
    }

    fn flush_byte(&mut self) {
        if self.bits > 0 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf = 0;
            self.bits = 0;
        }
    }
}

#[inline]
fn emit_lit_len(w: &mut BitWriter, sym: u32) {
    if sym <= 143 {
        w.write_huffman(0x30 + sym, 8);
    } else if sym <= 255 {
        w.write_huffman(0x190 + (sym - 144), 9);
    } else if sym <= 279 {
        w.write_huffman(sym - 256, 7);
    } else {
        w.write_huffman(0xc0 + (sym - 280), 8);
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];

const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

#[inline]
fn emit_match(w: &mut BitWriter, length: usize, distance: usize) {
    let len_u16 = length as u16;
    let mut lcode = 28usize;
    for i in 0..28 {
        if len_u16 < LEN_BASE[i + 1] {
            lcode = i;
            break;
        }
    }
    emit_lit_len(w, 257 + lcode as u32);
    let lextra = LEN_EXTRA[lcode] as u32;
    if lextra > 0 {
        w.write_bits((len_u16 - LEN_BASE[lcode]) as u32, lextra);
    }

    let dist_u16 = distance as u16;
    let mut dcode = 29usize;
    for i in 0..29 {
        if dist_u16 < DIST_BASE[i + 1] {
            dcode = i;
            break;
        }
    }
    w.write_huffman(dcode as u32, 5);
    let dextra = DIST_EXTRA[dcode] as u32;
    if dextra > 0 {
        w.write_bits((dist_u16 - DIST_BASE[dcode]) as u32, dextra);
    }
}

#[inline]
fn hash3(data: &[u8], pos: usize) -> usize {
    let v = (data[pos] as usize)
        | ((data[pos + 1] as usize) << 8)
        | ((data[pos + 2] as usize) << 16);
    ((v.wrapping_mul(0x1e35_a7bd)) >> 19) & 0x1fff
}

/// Compress `data` into an RFC 1950 zlib stream using LZ77 + fixed Huffman.
///
/// Optimized for RGBA graphics buffers (long transparent and flat-color runs),
/// typically achieving 20x–80x compression in microseconds with zero C/crate deps.
pub fn compress_zlib(data: &[u8]) -> Vec<u8> {
    let mut w = BitWriter::with_capacity((data.len() / 8).max(64));
    // Zlib header: CMF=0x78 (deflate, 32K window), FLG=0x01 (fast, valid FCHECK).
    w.out.push(0x78);
    w.out.push(0x01);

    // Deflate block header: BFINAL=1, BTYPE=01 (fixed Huffman).
    w.write_bits(0b011, 3);

    const HASH_SIZE: usize = 8192;
    const MAX_DIST: usize = 32_768;
    const MAX_LEN: usize = 258;
    const EMPTY: u32 = u32::MAX;

    let mut head = vec![EMPTY; HASH_SIZE];
    let n = data.len();
    let mut i = 0usize;

    while i < n {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;

        if i + 3 <= n {
            // Fast RLE check for 1-byte and 4-byte (RGBA pixel) repeats, plus hash match.
            let h = hash3(data, i);
            let prev = head[h];
            head[h] = i as u32;

            let candidates = [
                if i >= 4 { Some(i - 4) } else { None },
                if i >= 1 { Some(i - 1) } else { None },
                if prev != EMPTY {
                    Some(prev as usize)
                } else {
                    None
                },
            ];

            let max_possible = MAX_LEN.min(n - i);
            for cand in candidates.into_iter().flatten() {
                let dist = i - cand;
                if dist == 0 || dist > MAX_DIST {
                    continue;
                }
                if data[cand] != data[i] || data[cand + 1] != data[i + 1] || data[cand + 2] != data[i + 2] {
                    continue;
                }
                let mut len = 3;
                while len < max_possible && data[cand + len] == data[i + len] {
                    len += 1;
                }
                if len > best_len {
                    best_len = len;
                    best_dist = dist;
                    if best_len == max_possible {
                        break;
                    }
                }
            }
        }

        if best_len >= 3 {
            emit_match(&mut w, best_len, best_dist);
            // Insert intermediate positions into hash table for short matches.
            let end = (i + best_len).min(n.saturating_sub(2));
            let step_limit = (i + 8).min(end);
            for p in (i + 1)..step_limit {
                head[hash3(data, p)] = p as u32;
            }
            i += best_len;
        } else {
            emit_lit_len(&mut w, data[i] as u32);
            i += 1;
        }
    }

    // End-of-block symbol (256).
    emit_lit_len(&mut w, 256);
    w.flush_byte();

    let adler = adler32(data);
    w.out.extend_from_slice(&adler.to_be_bytes());
    w.out
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(payload);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encode an [`RgbaImage`] as a standard 8-bit RGBA PNG file.
pub fn encode_png(image: &RgbaImage) -> Vec<u8> {
    let row_bytes = (image.width as usize) * 4;
    let mut raw = Vec::with_capacity((row_bytes + 1) * image.height as usize);
    for y in 0..(image.height as usize) {
        raw.push(0); // PNG filter type 0 (None)
        let off = y * row_bytes;
        raw.extend_from_slice(&image.pixels[off..off + row_bytes]);
    }

    let compressed = compress_zlib(&raw);
    let mut out = Vec::with_capacity(compressed.len() + 64);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&image.width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&image.height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type: RGBA
    ihdr[10] = 0; // compression: deflate
    ihdr[11] = 0; // filter: adaptive
    ihdr[12] = 0; // interlace: none
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    push_png_chunk(&mut out, b"IDAT", &compressed);
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}
