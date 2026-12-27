//! Pure-Rust RFC 1950/1951 zlib compressor (LZ77 + fixed Huffman) and minimal
//! RGBA PNG encoder — zero external dependencies, zero unsafe code.

use std::cell::RefCell;

use crate::raster::RgbaImage;

const ADLER_MOD: u32 = 65_521;

/// Compute RFC 1950 Adler-32 checksum (16-byte unrolled for auto-vectorization).
pub fn adler32(data: &[u8]) -> u32 {
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for chunk in data.chunks(5552) {
        let mut iter = chunk.chunks_exact(16);
        for blk in iter.by_ref() {
            // Unrolled 16 bytes: s2 accumulates weighted sum without inner modulo.
            let mut sum = 0u32;
            let mut weighted = 0u32;
            for (idx, &b) in blk.iter().enumerate() {
                let v = b as u32;
                sum += v;
                weighted += v * (16 - idx as u32);
            }
            s2 += s1 * 16 + weighted;
            s1 += sum;
        }
        for &b in iter.remainder() {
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
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0usize;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                if (c & 1) != 0 {
                    c = (c >> 1) ^ 0xedb8_8320;
                } else {
                    c >>= 1;
                }
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    let mut crc: u32 = 0xffff_ffff;
    for &b in data {
        crc = TABLE[((crc ^ b as u32) & 0xff) as usize] ^ (crc >> 8);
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

    #[inline(always)]
    fn write_bits(&mut self, value: u32, count: u32) {
        self.buf |= (value as u64) << self.bits;
        self.bits += count;
        if self.bits >= 32 {
            self.out.extend_from_slice(&(self.buf as u32).to_le_bytes());
            self.buf >>= 32;
            self.bits -= 32;
        }
    }

    fn flush_byte(&mut self) {
        while self.bits >= 8 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
        if self.bits > 0 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf = 0;
            self.bits = 0;
        }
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

const fn rev_bits(code: u32, count: u32) -> u16 {
    (code.reverse_bits() >> (32 - count)) as u16
}

/// Pre-reversed fixed Huffman literal/length codes and bit lengths (RFC 1951).
const LIT_LEN_CODE: [u16; 286] = {
    let mut t = [0u16; 286];
    let mut s = 0usize;
    while s < 286 {
        let (code, bits) = if s <= 143 {
            (0x30 + s as u32, 8)
        } else if s <= 255 {
            (0x190 + (s as u32 - 144), 9)
        } else if s <= 279 {
            (s as u32 - 256, 7)
        } else {
            (0xc0 + (s as u32 - 280), 8)
        };
        t[s] = rev_bits(code, bits);
        s += 1;
    }
    t
};

const LIT_LEN_BITS: [u8; 286] = {
    let mut t = [0u8; 286];
    let mut s = 0usize;
    while s < 286 {
        t[s] = if s <= 143 {
            8
        } else if s <= 255 {
            9
        } else if s <= 279 {
            7
        } else {
            8
        };
        s += 1;
    }
    t
};

/// O(1) lookup from match length (3..=258) to length code index (0..=28).
const LEN_CODE_LUT: [u8; 259] = {
    let mut t = [0u8; 259];
    let mut len = 3usize;
    while len <= 258 {
        let mut idx = 28u8;
        let mut i = 0usize;
        while i < 28 {
            if (len as u16) < LEN_BASE[i + 1] {
                idx = i as u8;
                break;
            }
            i += 1;
        }
        t[len] = idx;
        len += 1;
    }
    t
};

/// Pre-reversed 5-bit fixed Huffman distance codes.
const DIST_REV_CODE: [u16; 30] = {
    let mut t = [0u16; 30];
    let mut i = 0usize;
    while i < 30 {
        t[i] = rev_bits(i as u32, 5);
        i += 1;
    }
    t
};

#[inline(always)]
fn dist_code(distance: usize) -> usize {
    let d = (distance - 1) as u32;
    if d < 4 {
        return d as usize;
    }
    let msb = 31 - d.leading_zeros();
    ((msb << 1) + ((d >> (msb - 1)) & 1)) as usize
}

#[inline(always)]
fn emit_lit_len(w: &mut BitWriter, sym: usize) {
    w.write_bits(LIT_LEN_CODE[sym] as u32, LIT_LEN_BITS[sym] as u32);
}

#[inline(always)]
fn emit_match(w: &mut BitWriter, length: usize, distance: usize) {
    let lcode = LEN_CODE_LUT[length] as usize;
    let sym = 257 + lcode;
    let lextra = LEN_EXTRA[lcode] as u32;
    let lbits = LIT_LEN_BITS[sym] as u32;
    let combined_len =
        (LIT_LEN_CODE[sym] as u32) | (((length as u32 - LEN_BASE[lcode] as u32) & 0x1f) << lbits);
    w.write_bits(combined_len, lbits + lextra);

    let dcode = dist_code(distance);
    let dextra = DIST_EXTRA[dcode] as u32;
    let combined_dist =
        (DIST_REV_CODE[dcode] as u32) | ((distance as u32 - DIST_BASE[dcode] as u32) << 5);
    w.write_bits(combined_dist, 5 + dextra);
}

#[inline(always)]
fn hash3(data: &[u8], pos: usize) -> usize {
    let v = (data[pos] as usize)
        | ((data[pos + 1] as usize) << 8)
        | ((data[pos + 2] as usize) << 16);
    ((v.wrapping_mul(0x1e35_a7bd)) >> 19) & 0x1fff
}

/// Fast match length comparison using 8-byte `u64` chunks (safe Rust).
#[inline(always)]
fn match_len(data: &[u8], cand: usize, pos: usize, max_len: usize) -> usize {
    let a = &data[cand..cand + max_len];
    let b = &data[pos..pos + max_len];
    let mut len = 0usize;
    while len + 8 <= max_len {
        let va = u64::from_ne_bytes(a[len..len + 8].try_into().unwrap());
        let vb = u64::from_ne_bytes(b[len..len + 8].try_into().unwrap());
        if va != vb {
            let diff = va ^ vb;
            #[cfg(target_endian = "little")]
            let matching = (diff.trailing_zeros() / 8) as usize;
            #[cfg(target_endian = "big")]
            let matching = (diff.leading_zeros() / 8) as usize;
            return len + matching;
        }
        len += 8;
    }
    while len < max_len && a[len] == b[len] {
        len += 1;
    }
    len
}

/// Fast-path repeat length for 4-byte (RGBA pixel) or 1-byte runs using `u64`.
#[inline(always)]
fn rle4_len(data: &[u8], pos: usize, max_len: usize) -> usize {
    let p = &data[pos - 4..pos];
    let pat64 = u64::from_ne_bytes([p[0], p[1], p[2], p[3], p[0], p[1], p[2], p[3]]);
    let slice = &data[pos..pos + max_len];
    let mut len = 0usize;
    while len + 8 <= max_len {
        let v = u64::from_ne_bytes(slice[len..len + 8].try_into().unwrap());
        if v != pat64 {
            let diff = v ^ pat64;
            #[cfg(target_endian = "little")]
            let matching = (diff.trailing_zeros() / 8) as usize;
            #[cfg(target_endian = "big")]
            let matching = (diff.leading_zeros() / 8) as usize;
            return len + matching;
        }
        len += 8;
    }
    while len < max_len && slice[len] == p[len & 3] {
        len += 1;
    }
    len
}

const HASH_SIZE: usize = 8192;

struct HashScratch {
    pos: Vec<u32>,
    gen: Vec<u32>,
    cur_gen: u32,
}

impl HashScratch {
    fn new() -> Self {
        Self {
            pos: vec![0u32; HASH_SIZE],
            gen: vec![0u32; HASH_SIZE],
            cur_gen: 1,
        }
    }

    #[inline]
    fn begin(&mut self) -> u32 {
        self.cur_gen = self.cur_gen.wrapping_add(1);
        if self.cur_gen == 0 {
            self.gen.fill(0);
            self.cur_gen = 1;
        }
        self.cur_gen
    }
}

thread_local! {
    static HASH_SCRATCH: RefCell<HashScratch> = RefCell::new(HashScratch::new());
}

/// Compress `data` into an RFC 1950 zlib stream using LZ77 + fixed Huffman.
///
/// Optimized for RGBA graphics buffers (long transparent and flat-color runs),
/// typically achieving 20x–80x compression in sub-millisecond time with zero
/// C/crate deps and zero unsafe code.
pub fn compress_zlib(data: &[u8]) -> Vec<u8> {
    let mut w = BitWriter::with_capacity((data.len() / 8).max(64));
    // Zlib header: CMF=0x78 (deflate, 32K window), FLG=0x01 (fast, valid FCHECK).
    w.out.push(0x78);
    w.out.push(0x01);

    // Deflate block header: BFINAL=1, BTYPE=01 (fixed Huffman).
    w.write_bits(0b011, 3);

    const MAX_DIST: usize = 32_768;
    const MAX_LEN: usize = 258;

    let n = data.len();
    HASH_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let gen = scratch.begin();
        let HashScratch {
            pos: ref mut head_pos,
            gen: ref mut head_gen,
            ..
        } = *scratch;

        let mut i = 0usize;
        while i < n {
            if i + 3 <= n {
                let max_possible = MAX_LEN.min(n - i);

                // Ultra-fast RGBA pixel / transparent-run RLE path (skips hashing on full runs).
                if i >= 4
                    && data[i] == data[i - 4]
                    && data[i + 1] == data[i - 3]
                    && data[i + 2] == data[i - 2]
                    && (max_possible < 4 || data[i + 3] == data[i - 1])
                {
                    let len = rle4_len(data, i, max_possible);
                    if len >= 3 {
                        emit_match(&mut w, len, 4);
                        i += len;
                        continue;
                    }
                }

                let h = hash3(data, i);
                let prev_valid = head_gen[h] == gen;
                let prev = head_pos[h] as usize;
                head_gen[h] = gen;
                head_pos[h] = i as u32;

                let mut best_len = 0usize;
                let mut best_dist = 0usize;

                if i >= 1
                    && data[i] == data[i - 1]
                    && data[i + 1] == data[i]
                    && data[i + 2] == data[i]
                {
                    let len = match_len(data, i - 1, i, max_possible);
                    if len > best_len {
                        best_len = len;
                        best_dist = 1;
                    }
                }

                if best_len < max_possible && prev_valid {
                    let dist = i - prev;
                    if dist > 0
                        && dist <= MAX_DIST
                        && data[prev] == data[i]
                        && data[prev + 1] == data[i + 1]
                        && data[prev + 2] == data[i + 2]
                    {
                        let len = match_len(data, prev, i, max_possible);
                        if len > best_len {
                            best_len = len;
                            best_dist = dist;
                        }
                    }
                }

                if best_len >= 3 {
                    emit_match(&mut w, best_len, best_dist);
                    if best_len < 32 {
                        let end = (i + best_len).min(n.saturating_sub(2));
                        let step_limit = (i + 4).min(end);
                        for p in (i + 1)..step_limit {
                            let hp = hash3(data, p);
                            head_gen[hp] = gen;
                            head_pos[hp] = p as u32;
                        }
                    }
                    i += best_len;
                    continue;
                }
            }

            emit_lit_len(&mut w, data[i] as usize);
            i += 1;
        }
    });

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
    let idat = compress_zlib(&raw);

    let mut png = Vec::with_capacity(64 + idat.len());
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&image.width.to_be_bytes());
    ihdr.extend_from_slice(&image.height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &idat);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

// ---------------------------------------------------------------------------
// Pure-Rust RFC 1950 / RFC 1951 zlib inflater (stored, fixed, dynamic Huffman)
// ---------------------------------------------------------------------------

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    fn ensure(&mut self, n: u32) {
        while self.bits < n && self.pos < self.data.len() {
            self.buf |= (self.data[self.pos] as u64) << self.bits;
            self.pos += 1;
            self.bits += 8;
        }
    }

    #[inline]
    fn read_bits(&mut self, n: u32) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        self.ensure(n);
        if self.bits < n {
            return None;
        }
        let v = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.bits -= n;
        Some(v)
    }

    fn align_byte(&mut self) {
        let drop = self.bits & 7;
        self.buf >>= drop;
        self.bits -= drop;
    }

    fn read_u16_le(&mut self) -> Option<u16> {
        self.align_byte();
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Some(lo | (hi << 8))
    }

    fn read_exact_bytes(&mut self, len: usize, out: &mut Vec<u8>) -> Option<()> {
        self.align_byte();
        let mut remaining = len;
        while remaining > 0 && self.bits >= 8 {
            out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.bits -= 8;
            remaining -= 1;
        }
        if remaining > 0 {
            if self.pos + remaining > self.data.len() {
                return None;
            }
            out.extend_from_slice(&self.data[self.pos..self.pos + remaining]);
            self.pos += remaining;
        }
        Some(())
    }
}

struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn from_lengths(lengths: &[u8]) -> Option<Self> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len as usize >= 16 {
                return None;
            }
            if len > 0 {
                counts[len as usize] += 1;
            }
        }
        let mut offsets = [0u16; 16];
        let mut total = 0u16;
        for bits in 1..16 {
            offsets[bits] = total;
            total = total.checked_add(counts[bits])?;
        }
        let mut symbols = vec![0u16; total as usize];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[len as usize] as usize;
                symbols[idx] = sym as u16;
                offsets[len as usize] += 1;
            }
        }
        Some(Self { counts, symbols })
    }

    #[inline]
    fn decode(&self, br: &mut BitReader<'_>) -> Option<u16> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for bits in 1..16 {
            code |= br.read_bits(1)? as i32;
            let count = self.counts[bits] as i32;
            if code - count < first {
                return self.symbols.get((index + (code - first)) as usize).copied();
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }
}

fn fixed_huffman() -> (Huffman, Huffman) {
    let mut lit = [0u8; 288];
    for v in &mut lit[0..=143] {
        *v = 8;
    }
    for v in &mut lit[144..=255] {
        *v = 9;
    }
    for v in &mut lit[256..=279] {
        *v = 7;
    }
    for v in &mut lit[280..=287] {
        *v = 8;
    }
    let dist = [5u8; 32];
    (
        Huffman::from_lengths(&lit).unwrap(),
        Huffman::from_lengths(&dist).unwrap(),
    )
}

fn read_dynamic_huffman(br: &mut BitReader<'_>) -> Option<(Huffman, Huffman)> {
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let hlit = br.read_bits(5)? as usize + 257;
    let hdist = br.read_bits(5)? as usize + 1;
    let hclen = br.read_bits(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return None;
    }
    let mut cl_lens = [0u8; 19];
    for i in 0..hclen {
        cl_lens[CL_ORDER[i]] = br.read_bits(3)? as u8;
    }
    let cl_tree = Huffman::from_lengths(&cl_lens)?;
    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let sym = cl_tree.decode(br)?;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let prev = *lengths.last()?;
                let rep = br.read_bits(2)? as usize + 3;
                for _ in 0..rep {
                    if lengths.len() >= total {
                        return None;
                    }
                    lengths.push(prev);
                }
            }
            17 => {
                let rep = br.read_bits(3)? as usize + 3;
                for _ in 0..rep {
                    if lengths.len() >= total {
                        return None;
                    }
                    lengths.push(0);
                }
            }
            18 => {
                let rep = br.read_bits(7)? as usize + 11;
                for _ in 0..rep {
                    if lengths.len() >= total {
                        return None;
                    }
                    lengths.push(0);
                }
            }
            _ => return None,
        }
    }
    let lit_tree = Huffman::from_lengths(&lengths[..hlit])?;
    let dist_tree = Huffman::from_lengths(&lengths[hlit..])?;
    Some((lit_tree, dist_tree))
}

/// Decompress an RFC 1950 zlib stream into raw bytes.
pub fn decompress_zlib(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 6 {
        return None;
    }
    let cmf = data[0];
    let flg = data[1];
    if (cmf & 0x0f) != 8 {
        return None;
    }
    if (((cmf as u16) << 8) | (flg as u16)) % 31 != 0 {
        return None;
    }
    let mut start = 2usize;
    if (flg & 0x20) != 0 {
        start += 4; // FDICT
    }
    if start >= data.len() {
        return None;
    }

    let mut br = BitReader::new(&data[start..]);
    let mut out = Vec::with_capacity(data.len().saturating_mul(4));

    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                let len = br.read_u16_le()? as usize;
                let nlen = br.read_u16_le()?;
                if (len as u16) != !nlen {
                    return None;
                }
                br.read_exact_bytes(len, &mut out)?;
            }
            1 | 2 => {
                let (lit_tree, dist_tree) = if btype == 1 {
                    fixed_huffman()
                } else {
                    read_dynamic_huffman(&mut br)?
                };
                loop {
                    let sym = lit_tree.decode(&mut br)?;
                    if sym < 256 {
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else {
                        let li = (sym as usize).checked_sub(257)?;
                        if li >= LEN_BASE.len() {
                            return None;
                        }
                        let length =
                            LEN_BASE[li] as usize + br.read_bits(LEN_EXTRA[li] as u32)? as usize;
                        let di = dist_tree.decode(&mut br)? as usize;
                        if di >= DIST_BASE.len() {
                            return None;
                        }
                        let dist =
                            DIST_BASE[di] as usize + br.read_bits(DIST_EXTRA[di] as u32)? as usize;
                        if dist == 0 || dist > out.len() {
                            return None;
                        }
                        out.reserve(length);
                        for _ in 0..length {
                            let b = out[out.len() - dist];
                            out.push(b);
                        }
                    }
                }
            }
            _ => return None,
        }
        if bfinal == 1 {
            break;
        }
    }
    Some(out)
}
