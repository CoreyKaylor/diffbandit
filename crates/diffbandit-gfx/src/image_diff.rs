//! Visual Image Diffing engine: zero-dependency PNG & BMP decoding (plus
//! external CLI fallback for SVG/JPEG/WebP/GIF/AVIF/HEIC), YIQ perceptual
//! pixel diffing with anti-aliasing suppression, connected-component "Image
//! Hunk" clustering, 5-mode viewport compositing, Display P3 color conversion,
//! and fused Kitty Graphics Protocol wire encoding.
//!
//! Pure safe Rust (`#![deny(unsafe_code)]`), zero external crate dependencies.

use std::path::Path;
use std::process::Command;

use crate::color::{srgb_to_display_p3, Rgb};
use crate::kitty::{self, TransmitOptions};
use crate::raster::RgbaImage;
use crate::zlib;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ImageFormat {
    Unknown = 0,
    Png = 1,
    Jpeg = 2,
    Webp = 3,
    Gif = 4,
    Bmp = 5,
    Ico = 6,
    Tiff = 7,
    Qoi = 8,
    Tga = 9,
    Avif = 10,
    Svg = 11,
    RawRgba = 12,
}

impl ImageFormat {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Png,
            2 => Self::Jpeg,
            3 => Self::Webp,
            4 => Self::Gif,
            5 => Self::Bmp,
            6 => Self::Ico,
            7 => Self::Tiff,
            8 => Self::Qoi,
            9 => Self::Tga,
            10 => Self::Avif,
            11 => Self::Svg,
            12 => Self::RawRgba,
            _ => Self::Unknown,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Webp => "WEBP",
            Self::Gif => "GIF",
            Self::Bmp => "BMP",
            Self::Ico => "ICO",
            Self::Tiff => "TIFF",
            Self::Qoi => "QOI",
            Self::Tga => "TGA",
            Self::Avif => "AVIF",
            Self::Svg => "SVG",
            Self::RawRgba => "RGBA",
            Self::Unknown => "IMG",
        }
    }

    pub const fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Bmp => "bmp",
            Self::Ico => "ico",
            Self::Tiff => "tiff",
            Self::Qoi => "qoi",
            Self::Tga => "tga",
            Self::Avif => "avif",
            Self::Svg => "svg",
            Self::RawRgba => "rgba",
            Self::Unknown => "img",
        }
    }
}

pub fn detect_format_path(path: &str) -> ImageFormat {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => ImageFormat::Png,
        Some("jpg" | "jpeg" | "jpe") => ImageFormat::Jpeg,
        Some("webp") => ImageFormat::Webp,
        Some("gif") => ImageFormat::Gif,
        Some("bmp") => ImageFormat::Bmp,
        Some("ico") => ImageFormat::Ico,
        Some("tif" | "tiff") => ImageFormat::Tiff,
        Some("qoi") => ImageFormat::Qoi,
        Some("tga") => ImageFormat::Tga,
        Some("avif") => ImageFormat::Avif,
        Some("svg") => ImageFormat::Svg,
        _ => ImageFormat::Unknown,
    }
}

pub fn detect_format_bytes(bytes: &[u8]) -> ImageFormat {
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        return ImageFormat::Png;
    }
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return ImageFormat::Jpeg;
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return ImageFormat::Webp;
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return ImageFormat::Gif;
    }
    if bytes.len() >= 18 && &bytes[..2] == b"BM" {
        return ImageFormat::Bmp;
    }
    if bytes.len() >= 4 && &bytes[..4] == b"qoif" {
        return ImageFormat::Qoi;
    }
    if bytes.len() >= 22 && &bytes[..4] == b"\0\0\x01\0" {
        return ImageFormat::Ico;
    }
    if bytes.len() >= 8 && (&bytes[..4] == b"II*\0" || &bytes[..4] == b"MM\0*") {
        return ImageFormat::Tiff;
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && (&bytes[8..12] == b"avif" || &bytes[8..12] == b"avis") {
        return ImageFormat::Avif;
    }
    let head_len = bytes.len().min(1024);
    if !bytes[..head_len].contains(&0) {
        if let Ok(s) = std::str::from_utf8(&bytes[..head_len]) {
            if s.contains("<svg") {
                return ImageFormat::Svg;
            }
        }
    }
    ImageFormat::Unknown
}

pub fn is_image_path(path: &str) -> bool {
    detect_format_path(path) != ImageFormat::Unknown
}

/// Decoded RGBA8 image held in memory.
#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub format: ImageFormat,
    pub has_alpha: bool,
    pub pixels: Vec<u8>,
}

impl DecodedImage {
    #[inline]
    pub fn pixel_at(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let o = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.pixels[o],
            self.pixels[o + 1],
            self.pixels[o + 2],
            self.pixels[o + 3],
        ]
    }

    pub fn downsample(self, max_dim: u32) -> Self {
        if max_dim == 0 || (self.width <= max_dim && self.height <= max_dim) {
            return self;
        }
        let sw = self.width as usize;
        let sh = self.height as usize;
        let scale = (max_dim as f64) / (sw.max(sh) as f64);
        let dw = ((sw as f64) * scale).round().max(1.0) as usize;
        let dh = ((sh as f64) * scale).round().max(1.0) as usize;
        let mut dst = vec![0u8; dw * dh * 4];
        for dy in 0..dh {
            let fy = ((dy as f64) + 0.5) * (sh as f64) / (dh as f64) - 0.5;
            let y0 = (fy.floor() as isize).clamp(0, (sh - 1) as isize) as usize;
            let y1 = (y0 + 1).min(sh - 1);
            let wy = (fy - y0 as f64).clamp(0.0, 1.0);
            let iwy = 1.0 - wy;
            for dx in 0..dw {
                let fx = ((dx as f64) + 0.5) * (sw as f64) / (dw as f64) - 0.5;
                let x0 = (fx.floor() as isize).clamp(0, (sw - 1) as isize) as usize;
                let x1 = (x0 + 1).min(sw - 1);
                let wx = (fx - x0 as f64).clamp(0.0, 1.0);
                let iwx = 1.0 - wx;
                let w00 = iwx * iwy;
                let w10 = wx * iwy;
                let w01 = iwx * wy;
                let w11 = wx * wy;
                let o00 = (y0 * sw + x0) * 4;
                let o10 = (y0 * sw + x1) * 4;
                let o01 = (y1 * sw + x0) * 4;
                let o11 = (y1 * sw + x1) * 4;
                let doff = (dy * dw + dx) * 4;
                for c in 0..4 {
                    let v = self.pixels[o00 + c] as f64 * w00
                        + self.pixels[o10 + c] as f64 * w10
                        + self.pixels[o01 + c] as f64 * w01
                        + self.pixels[o11 + c] as f64 * w11;
                    dst[doff + c] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        Self {
            width: dw as u32,
            height: dh as u32,
            orig_width: self.orig_width,
            orig_height: self.orig_height,
            format: self.format,
            has_alpha: self.has_alpha,
            pixels: dst,
        }
    }
}

// ---------------------------------------------------------------------------
// Built-in PNG & BMP decoders (zero external dependencies)
// ---------------------------------------------------------------------------

#[inline]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let ai = a as i32;
    let bi = b as i32;
    let ci = c as i32;
    let p = ai + bi - ci;
    let pa = (p - ai).abs();
    let pb = (p - bi).abs();
    let pc = (p - ci).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn scale_sample(val: u8, depth: u8) -> u8 {
    match depth {
        1 => if val != 0 { 255 } else { 0 },
        2 => val * 85,
        4 => val * 17,
        _ => val,
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_png_pass(
    raw: &[u8],
    pos: &mut usize,
    pw: usize,
    ph: usize,
    depth: u8,
    ctype: u8,
    bpp: usize,
    stride: usize,
    palette: &[[u8; 4]],
    trns: Option<&[u8]>,
    dst: &mut [u8],
    img_w: usize,
    x0: usize,
    y0: usize,
    dx: usize,
    dy: usize,
) -> Option<()> {
    let mut prev = vec![0u8; stride];
    let mut cur = vec![0u8; stride];
    let trns_gray = if ctype == 0 {
        trns.filter(|t| t.len() >= 2)
            .map(|t| u16::from_be_bytes([t[0], t[1]]))
    } else {
        None
    };
    let trns_rgb = if ctype == 2 {
        trns.filter(|t| t.len() >= 6).map(|t| {
            (
                u16::from_be_bytes([t[0], t[1]]),
                u16::from_be_bytes([t[2], t[3]]),
                u16::from_be_bytes([t[4], t[5]]),
            )
        })
    } else {
        None
    };

    for py in 0..ph {
        if *pos >= raw.len() {
            return None;
        }
        let filter = raw[*pos];
        *pos += 1;
        if *pos + stride > raw.len() {
            return None;
        }
        let row_in = &raw[*pos..*pos + stride];
        *pos += stride;

        for i in 0..stride {
            let x = row_in[i];
            let a = if i >= bpp { cur[i - bpp] } else { 0 };
            let b = prev[i];
            let c = if i >= bpp { prev[i - bpp] } else { 0 };
            cur[i] = match filter {
                0 => x,
                1 => x.wrapping_add(a),
                2 => x.wrapping_add(b),
                3 => x.wrapping_add(((a as u16 + b as u16) >> 1) as u8),
                4 => x.wrapping_add(paeth(a, b, c)),
                _ => return None,
            };
        }

        let row_base = (y0 + py * dy) * img_w;
        match (ctype, depth) {
            (6, 8) => {
                for px in 0..pw {
                    let s = px * 4;
                    let o = (row_base + x0 + px * dx) * 4;
                    dst[o..o + 4].copy_from_slice(&cur[s..s + 4]);
                }
            }
            (2, 8) => {
                for px in 0..pw {
                    let s = px * 3;
                    let (r, g, b) = (cur[s], cur[s + 1], cur[s + 2]);
                    let a = match trns_rgb {
                        Some((tr, tg, tb))
                            if r as u16 == tr && g as u16 == tg && b as u16 == tb =>
                        {
                            0
                        }
                        _ => 255,
                    };
                    let o = (row_base + x0 + px * dx) * 4;
                    dst[o] = r;
                    dst[o + 1] = g;
                    dst[o + 2] = b;
                    dst[o + 3] = a;
                }
            }
            (3, d) => {
                let mask = (1u8 << d) - 1;
                let ppb = (8 / d) as usize;
                for px in 0..pw {
                    let bi = px / ppb;
                    let shift = (ppb - 1 - (px % ppb)) * (d as usize);
                    let idx = ((cur[bi] >> shift) & mask) as usize;
                    let p = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                    let o = (row_base + x0 + px * dx) * 4;
                    dst[o..o + 4].copy_from_slice(&p);
                }
            }
            (0, 16) => {
                for px in 0..pw {
                    let s = px * 2;
                    let v16 = u16::from_be_bytes([cur[s], cur[s + 1]]);
                    let g = cur[s];
                    let a = if trns_gray == Some(v16) { 0 } else { 255 };
                    let o = (row_base + x0 + px * dx) * 4;
                    dst[o] = g;
                    dst[o + 1] = g;
                    dst[o + 2] = g;
                    dst[o + 3] = a;
                }
            }
            (0, d) => {
                let mask = (1u8 << d) - 1;
                let ppb = (8 / d) as usize;
                for px in 0..pw {
                    let bi = px / ppb;
                    let shift = (ppb - 1 - (px % ppb)) * (d as usize);
                    let rv = (cur[bi] >> shift) & mask;
                    let g = scale_sample(rv, d);
                    let a = if trns_gray == Some(rv as u16) { 0 } else { 255 };
                    let o = (row_base + x0 + px * dx) * 4;
                    dst[o] = g;
                    dst[o + 1] = g;
                    dst[o + 2] = g;
                    dst[o + 3] = a;
                }
            }
            (4, d) => {
                let step = if d == 16 { 4 } else { 2 };
                let a_off = if d == 16 { 2 } else { 1 };
                for px in 0..pw {
                    let s = px * step;
                    let g = cur[s];
                    let a = cur[s + a_off];
                    let o = (row_base + x0 + px * dx) * 4;
                    dst[o] = g;
                    dst[o + 1] = g;
                    dst[o + 2] = g;
                    dst[o + 3] = a;
                }
            }
            (2, 16) => {
                for px in 0..pw {
                    let s = px * 6;
                    let r16 = u16::from_be_bytes([cur[s], cur[s + 1]]);
                    let g16 = u16::from_be_bytes([cur[s + 2], cur[s + 3]]);
                    let b16 = u16::from_be_bytes([cur[s + 4], cur[s + 5]]);
                    let a = if trns_rgb == Some((r16, g16, b16)) { 0 } else { 255 };
                    let o = (row_base + x0 + px * dx) * 4;
                    dst[o] = cur[s];
                    dst[o + 1] = cur[s + 2];
                    dst[o + 2] = cur[s + 4];
                    dst[o + 3] = a;
                }
            }
            (6, 16) => {
                for px in 0..pw {
                    let s = px * 8;
                    let o = (row_base + x0 + px * dx) * 4;
                    dst[o] = cur[s];
                    dst[o + 1] = cur[s + 2];
                    dst[o + 2] = cur[s + 4];
                    dst[o + 3] = cur[s + 6];
                }
            }
            _ => return None,
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    Some(())
}

pub fn decode_png(bytes: &[u8], max_dim: u32) -> Option<DecodedImage> {
    if bytes.len() < 33 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut pos = 8usize;
    let mut w = 0u32;
    let mut h = 0u32;
    let mut depth = 0u8;
    let mut ctype = 255u8;
    let mut interlace = 0u8;
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut trns: Option<Vec<u8>> = None;
    let mut idat = Vec::new();

    while pos + 12 <= bytes.len() {
        let clen = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
        let tag = &bytes[pos + 4..pos + 8];
        let dstart = pos + 8;
        let dend = dstart.checked_add(clen)?;
        if dend + 4 > bytes.len() {
            break;
        }
        let chunk = &bytes[dstart..dend];
        match tag {
            b"IHDR" if clen >= 13 => {
                w = u32::from_be_bytes(chunk[0..4].try_into().ok()?);
                h = u32::from_be_bytes(chunk[4..8].try_into().ok()?);
                depth = chunk[8];
                ctype = chunk[9];
                if chunk[10] != 0 || chunk[11] != 0 || chunk[12] > 1 {
                    return None;
                }
                interlace = chunk[12];
            }
            b"PLTE" => {
                palette.clear();
                for rgb in chunk.chunks_exact(3) {
                    palette.push([rgb[0], rgb[1], rgb[2], 255]);
                }
            }
            b"tRNS" => {
                trns = Some(chunk.to_vec());
            }
            b"IDAT" => {
                idat.extend_from_slice(chunk);
            }
            b"IEND" => break,
            _ => {}
        }
        pos = dend + 4;
    }

    let channels: usize = match ctype {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    if w == 0 || h == 0 || (w as u64) * (h as u64) > 64_000_000 {
        return None;
    }
    if ctype == 3 {
        if let Some(ref t) = trns {
            for (i, &a) in t.iter().enumerate() {
                if let Some(p) = palette.get_mut(i) {
                    p[3] = a;
                }
            }
        }
    }

    let raw = zlib::decompress_zlib(&idat)?;
    let bpp = (channels * depth as usize).div_ceil(8).max(1);
    let wu = w as usize;
    let hu = h as usize;
    let mut dst = vec![0u8; wu * hu * 4];
    let mut rpos = 0usize;

    if interlace == 0 {
        let stride = (wu * channels * depth as usize).div_ceil(8);
        decode_png_pass(
            &raw, &mut rpos, wu, hu, depth, ctype, bpp, stride, &palette, trns.as_deref(),
            &mut dst, wu, 0, 0, 1, 1,
        )?;
    } else {
        const ADAM7: [(usize, usize, usize, usize); 7] = [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ];
        for (x0, y0, dx, dy) in ADAM7 {
            let pw = if wu > x0 { (wu - x0).div_ceil(dx) } else { 0 };
            let ph = if hu > y0 { (hu - y0).div_ceil(dy) } else { 0 };
            if pw > 0 && ph > 0 {
                let stride = (pw * channels * depth as usize).div_ceil(8);
                decode_png_pass(
                    &raw, &mut rpos, pw, ph, depth, ctype, bpp, stride, &palette, trns.as_deref(),
                    &mut dst, wu, x0, y0, dx, dy,
                )?;
            }
        }
    }

    let img = DecodedImage {
        width: w,
        height: h,
        orig_width: w,
        orig_height: h,
        format: ImageFormat::Png,
        has_alpha: ctype == 4 || ctype == 6 || trns.is_some(),
        pixels: dst,
    };
    Some(img.downsample(max_dim))
}

pub fn decode_bmp(bytes: &[u8], max_dim: u32) -> Option<DecodedImage> {
    if bytes.len() < 54 || &bytes[..2] != b"BM" {
        return None;
    }
    let pix_off = u32::from_le_bytes(bytes[10..14].try_into().ok()?) as usize;
    let w = i32::from_le_bytes(bytes[18..22].try_into().ok()?);
    let h = i32::from_le_bytes(bytes[22..26].try_into().ok()?);
    let bpp = u16::from_le_bytes(bytes[28..30].try_into().ok()?);
    let comp = u32::from_le_bytes(bytes[30..34].try_into().ok()?);
    if w <= 0 || h == 0 || (bpp != 24 && bpp != 32) || (comp != 0 && comp != 3) {
        return None;
    }
    let wu = w as usize;
    let hu = h.unsigned_abs() as usize;
    let top_down = h < 0;
    let row_bytes = (wu * bpp as usize).div_ceil(32) * 4;
    if pix_off + row_bytes * hu > bytes.len() {
        return None;
    }
    let step = (bpp / 8) as usize;
    let mut dst = vec![0u8; wu * hu * 4];
    for y in 0..hu {
        let sy = if top_down { y } else { hu - 1 - y };
        let rbase = pix_off + sy * row_bytes;
        for x in 0..wu {
            let p = rbase + x * step;
            let o = (y * wu + x) * 4;
            dst[o] = bytes[p + 2];
            dst[o + 1] = bytes[p + 1];
            dst[o + 2] = bytes[p];
            dst[o + 3] = if step == 4 { bytes[p + 3] } else { 255 };
        }
    }
    Some(
        DecodedImage {
            width: wu as u32,
            height: hu as u32,
            orig_width: wu as u32,
            orig_height: hu as u32,
            format: ImageFormat::Bmp,
            has_alpha: bpp == 32,
            pixels: dst,
        }
        .downsample(max_dim),
    )
}

fn decode_via_cli(bytes: &[u8], fmt: ImageFormat, max_dim: u32) -> Option<DecodedImage> {
    let cap = if max_dim > 0 { max_dim } else { 4096 };
    let pid = std::process::id();
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_in = std::env::temp_dir().join(format!("diffbandit-img-{pid}-{seq}.{}", fmt.ext()));
    std::fs::write(&tmp_in, bytes).ok()?;

    let png_out: Option<Vec<u8>> = if fmt == ImageFormat::Svg {
        let target = cap.min(1600).to_string();
        let tmp_out = std::env::temp_dir().join(format!("diffbandit-img-{pid}-{seq}.out.png"));
        let res = Command::new("resvg")
            .args(["--width", &target])
            .arg(&tmp_in)
            .arg(&tmp_out)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|_| std::fs::read(&tmp_out).ok())
            .or_else(|| {
                Command::new("rsvg-convert")
                    .args(["-f", "png", "-w", &target, "--keep-aspect-ratio"])
                    .arg(&tmp_in)
                    .output()
                    .ok()
                    .filter(|o| o.status.success() && !o.stdout.is_empty())
                    .map(|o| o.stdout)
            })
            .or_else(|| {
                let resize = format!("{target}x{target}>");
                for bin in ["magick", "convert"] {
                    if let Ok(o) = Command::new(bin)
                        .args(["-background", "none", "-density", "192"])
                        .arg(&tmp_in)
                        .args(["-resize", &resize, "png:-"])
                        .output()
                    {
                        if o.status.success() && !o.stdout.is_empty() {
                            return Some(o.stdout);
                        }
                    }
                }
                None
            });
        let _ = std::fs::remove_file(&tmp_out);
        res
    } else {
        let resize = format!("{cap}x{cap}>");
        let mut out = None;
        for bin in ["magick", "convert"] {
            let arg_in = format!("{}[0]", tmp_in.display());
            if let Ok(o) = Command::new(bin)
                .args([&arg_in, "-auto-orient", "-resize", &resize, "png:-"])
                .output()
            {
                if o.status.success() && !o.stdout.is_empty() {
                    out = Some(o.stdout);
                    break;
                }
            }
        }
        if out.is_none() {
            let vf = format!(
                "scale='min({cap},iw)':'min({cap},ih)':force_original_aspect_ratio=decrease"
            );
            if let Ok(o) = Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-i"])
                .arg(&tmp_in)
                .args(["-frames:v", "1", "-vf", &vf, "-f", "image2pipe", "-vcodec", "png", "-"])
                .output()
            {
                if o.status.success() && !o.stdout.is_empty() {
                    out = Some(o.stdout);
                }
            }
        }
        if out.is_none() {
            let tmp_out = std::env::temp_dir().join(format!("diffbandit-img-{pid}-{seq}.sips.png"));
            if let Ok(o) = Command::new("sips")
                .args(["-s", "format", "png", "-Z", &cap.to_string()])
                .arg(&tmp_in)
                .args(["--out"])
                .arg(&tmp_out)
                .output()
            {
                if o.status.success() {
                    out = std::fs::read(&tmp_out).ok();
                }
            }
            let _ = std::fs::remove_file(&tmp_out);
        }
        out
    };

    let _ = std::fs::remove_file(&tmp_in);
    let mut img = decode_png(&png_out?, max_dim)?;
    img.format = fmt;
    Some(img)
}

/// Decode compressed image bytes (PNG/BMP natively, SVG/JPEG/WebP/GIF/etc. via CLI fallback).
pub fn decode_image_bytes(
    bytes: &[u8],
    format_hint: ImageFormat,
    max_dim: u32,
) -> Option<DecodedImage> {
    if bytes.is_empty() {
        return None;
    }
    let detected = detect_format_bytes(bytes);
    let fmt = if detected != ImageFormat::Unknown {
        detected
    } else {
        format_hint
    };
    match fmt {
        ImageFormat::Png => decode_png(bytes, max_dim),
        ImageFormat::Bmp => decode_bmp(bytes, max_dim),
        ImageFormat::Unknown | ImageFormat::RawRgba => None,
        other => decode_via_cli(bytes, other, max_dim),
    }
}

pub fn decode_image_file(path: &Path, max_dim: u32) -> Option<DecodedImage> {
    let bytes = std::fs::read(path).ok()?;
    let hint = path
        .to_str()
        .map(detect_format_path)
        .unwrap_or(ImageFormat::Unknown);
    decode_image_bytes(&bytes, hint, max_dim)
}

// ---------------------------------------------------------------------------
// Perceptual YIQ Pixel Diff & Connected-Component Image Hunks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ImageAnchor {
    TopLeft = 0,
    Center = 1,
    Scale = 2,
}

impl ImageAnchor {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Center,
            2 => Self::Scale,
            _ => Self::TopLeft,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::TopLeft => "top-left",
            Self::Center => "center",
            Self::Scale => "scale",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::TopLeft => Self::Center,
            Self::Center => Self::Scale,
            Self::Scale => Self::TopLeft,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ImageDiffSpec {
    pub threshold: f32,
    pub ignore_antialiasing: bool,
    pub anchor: ImageAnchor,
    pub cluster_radius_px: u16,
    pub max_regions: u32,
}

impl Default for ImageDiffSpec {
    fn default() -> Self {
        Self {
            threshold: 0.05,
            ignore_antialiasing: true,
            anchor: ImageAnchor::TopLeft,
            cluster_radius_px: 12,
            max_regions: 64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageDiffRegion {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub changed_pixels: u32,
    pub max_delta: f32,
}

#[derive(Debug, Clone)]
pub struct ImageDiffAnalysis {
    pub changed_pixels: u64,
    pub total_pixels: u64,
    pub changed_ratio: f64,
    pub mae: f64,
    pub psnr: f64,
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub size_mismatch: bool,
    pub identical: bool,
    pub regions: Vec<ImageDiffRegion>,
    pub mask: Vec<u8>,
    pub delta_map: Vec<f32>,
}

#[inline]
pub fn sample_aligned(
    img: Option<&DecodedImage>,
    x: i32,
    y: i32,
    cw: i32,
    ch: i32,
    anchor: ImageAnchor,
) -> ([u8; 4], bool) {
    let Some(img) = img else {
        return ([0, 0, 0, 0], false);
    };
    let iw = img.width as i32;
    let ih = img.height as i32;
    let (sx, sy) = match anchor {
        ImageAnchor::TopLeft => (x, y),
        ImageAnchor::Center => (x - (cw - iw) / 2, y - (ch - ih) / 2),
        ImageAnchor::Scale => ((x * iw) / cw.max(1), (y * ih) / ch.max(1)),
    };
    if sx < 0 || sy < 0 || sx >= iw || sy >= ih {
        return ([0, 0, 0, 0], false);
    }
    let o = ((sy as usize) * (img.width as usize) + (sx as usize)) * 4;
    (
        [
            img.pixels[o],
            img.pixels[o + 1],
            img.pixels[o + 2],
            img.pixels[o + 3],
        ],
        true,
    )
}

#[inline]
fn yiq_delta_sq(p1: [u8; 4], p2: [u8; 4]) -> f64 {
    if p1 == p2 {
        return 0.0;
    }
    let blend = |p: [u8; 4]| -> (f64, f64, f64) {
        if p[3] == 255 {
            (p[0] as f64, p[1] as f64, p[2] as f64)
        } else {
            let k = p[3] as f64 / 255.0;
            let inv = 128.0 * (1.0 - k);
            (
                p[0] as f64 * k + inv,
                p[1] as f64 * k + inv,
                p[2] as f64 * k + inv,
            )
        }
    };
    let (r1, g1, b1) = blend(p1);
    let (r2, g2, b2) = blend(p2);
    let dr = r1 - r2;
    let dg = g1 - g2;
    let db = b1 - b2;
    let y = dr * 0.298_895_31 + dg * 0.586_622_47 + db * 0.114_482_23;
    let i = dr * 0.595_977_99 - dg * 0.274_176_10 - db * 0.321_801_89;
    let q = dr * 0.211_470_17 - dg * 0.522_617_11 + db * 0.311_146_94;
    ((0.5053 * y * y + 0.299 * i * i + 0.1957 * q * q) / 35_215.0).min(1.0)
}

#[inline]
fn luma_at(img: &DecodedImage, x: i32, y: i32, cw: i32, ch: i32, anchor: ImageAnchor) -> Option<f64> {
    let (p, ok) = sample_aligned(Some(img), x, y, cw, ch, anchor);
    if !ok {
        return None;
    }
    let k = p[3] as f64 / 255.0;
    let inv = 128.0 * (1.0 - k);
    let r = p[0] as f64 * k + inv;
    let g = p[1] as f64 * k + inv;
    let b = p[2] as f64 * k + inv;
    Some(r * 0.298_895_31 + g * 0.586_622_47 + b * 0.114_482_23)
}

fn has_many_siblings(img: &DecodedImage, x: i32, y: i32, cw: i32, ch: i32, anchor: ImageAnchor) -> bool {
    let (p0, ok0) = sample_aligned(Some(img), x, y, cw, ch, anchor);
    if !ok0 {
        return false;
    }
    let x0 = (x - 1).max(0);
    let x1 = (x + 1).min(cw - 1);
    let y0 = (y - 1).max(0);
    let y1 = (y + 1).min(ch - 1);
    let mut zeroes = usize::from(x == x0 || x == x1 || y == y0 || y == y1);
    for ny in y0..=y1 {
        for nx in x0..=x1 {
            if nx == x && ny == y {
                continue;
            }
            let (pn, _) = sample_aligned(Some(img), nx, ny, cw, ch, anchor);
            if pn == p0 {
                zeroes += 1;
                if zeroes > 2 {
                    return true;
                }
            }
        }
    }
    false
}

fn is_antialiased(
    img1: &DecodedImage,
    img2: &DecodedImage,
    x: i32,
    y: i32,
    cw: i32,
    ch: i32,
    anchor: ImageAnchor,
) -> bool {
    let Some(yc) = luma_at(img1, x, y, cw, ch, anchor) else {
        return false;
    };
    let x0 = (x - 1).max(0);
    let x1 = (x + 1).min(cw - 1);
    let y0 = (y - 1).max(0);
    let y1 = (y + 1).min(ch - 1);
    let mut zeroes = usize::from(x == x0 || x == x1 || y == y0 || y == y1);
    let mut min_d = 0.0f64;
    let mut max_d = 0.0f64;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (x, y, x, y);

    for ny in y0..=y1 {
        for nx in x0..=x1 {
            if nx == x && ny == y {
                continue;
            }
            if let Some(yn) = luma_at(img1, nx, ny, cw, ch, anchor) {
                let d = yn - yc;
                if d == 0.0 {
                    zeroes += 1;
                    if zeroes > 2 {
                        return false;
                    }
                } else if d < min_d {
                    min_d = d;
                    min_x = nx;
                    min_y = ny;
                } else if d > max_d {
                    max_d = d;
                    max_x = nx;
                    max_y = ny;
                }
            }
        }
    }
    if min_d == 0.0 || max_d == 0.0 {
        return false;
    }
    (has_many_siblings(img1, min_x, min_y, cw, ch, anchor)
        && has_many_siblings(img2, min_x, min_y, cw, ch, anchor))
        || (has_many_siblings(img1, max_x, max_y, cw, ch, anchor)
            && has_many_siblings(img2, max_x, max_y, cw, ch, anchor))
}

pub fn analyze_image_diff(
    left: Option<&DecodedImage>,
    right: Option<&DecodedImage>,
    spec: &ImageDiffSpec,
) -> ImageDiffAnalysis {
    let lw = left.map_or(0, |i| i.width);
    let lh = left.map_or(0, |i| i.height);
    let rw = right.map_or(0, |i| i.width);
    let rh = right.map_or(0, |i| i.height);
    let cw = lw.max(rw).max(1) as usize;
    let ch = lh.max(rh).max(1) as usize;
    let total = cw * ch;

    let thresh = spec.threshold.clamp(0.0, 1.0) as f64;
    let thresh_sq = thresh * thresh;
    let mut mask = vec![0u8; total];
    let mut delta_map = vec![0.0f32; total];
    let mut changed: u64 = 0;
    let mut abs_sum = 0.0f64;
    let mut sq_sum = 0.0f64;

    for y in 0..ch {
        let ro = y * cw;
        for x in 0..cw {
            let p = ro + x;
            let (p1, in_l) = sample_aligned(left, x as i32, y as i32, cw as i32, ch as i32, spec.anchor);
            let (p2, in_r) = sample_aligned(right, x as i32, y as i32, cw as i32, ch as i32, spec.anchor);
            match (in_l, in_r) {
                (false, false) => {}
                (false, true) => {
                    mask[p] = 2;
                    delta_map[p] = 0.75;
                    changed += 1;
                }
                (true, false) => {
                    mask[p] = 3;
                    delta_map[p] = 0.75;
                    changed += 1;
                }
                (true, true) => {
                    if p1 != p2 {
                        let dr = (p1[0] as i32 - p2[0] as i32).abs() as f64;
                        let dg = (p1[1] as i32 - p2[1] as i32).abs() as f64;
                        let db = (p1[2] as i32 - p2[2] as i32).abs() as f64;
                        let da = (p1[3] as i32 - p2[3] as i32).abs() as f64;
                        abs_sum += (dr + dg + db) / 3.0;
                        sq_sum += (dr * dr + dg * dg + db * db) / 3.0;
                        let dsq = yiq_delta_sq(p1, p2);
                        delta_map[p] = dsq.sqrt() as f32;
                        if dsq > thresh_sq || (da / 255.0) > thresh {
                            let aa = spec.ignore_antialiasing
                                && left.zip(right).is_some_and(|(l, r)| {
                                    is_antialiased(l, r, x as i32, y as i32, cw as i32, ch as i32, spec.anchor)
                                        || is_antialiased(r, l, x as i32, y as i32, cw as i32, ch as i32, spec.anchor)
                                });
                            if aa {
                                mask[p] = 4;
                            } else {
                                mask[p] = 1;
                                changed += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    // Coarse-grid 8-connected component clustering into Image Hunks
    let cell = (spec.cluster_radius_px as usize).max(4);
    let gw = cw.div_ceil(cell);
    let gh = ch.div_ceil(cell);
    let mut grid = vec![0u8; gw * gh];
    for y in 0..ch {
        let gyo = (y / cell) * gw;
        let ro = y * cw;
        for x in 0..cw {
            let m = mask[ro + x];
            if matches!(m, 1..=3) {
                grid[gyo + x / cell] = 1;
            }
        }
    }

    let mut vis = vec![0u8; gw * gh];
    let mut regions = Vec::new();
    let mut queue = Vec::new();
    for gy in 0..gh {
        for gx in 0..gw {
            let gi = gy * gw + gx;
            if grid[gi] == 0 || vis[gi] != 0 {
                continue;
            }
            vis[gi] = 1;
            queue.clear();
            queue.push((gx, gy));
            let mut min_x = cw;
            let mut min_y = ch;
            let mut max_x = 0usize;
            let mut max_y = 0usize;
            let mut count = 0u32;
            let mut max_d = 0.0f32;
            while let Some((cx, cy)) = queue.pop() {
                let x0 = cx * cell;
                let y0 = cy * cell;
                let x1 = (x0 + cell - 1).min(cw - 1);
                let y1 = (y0 + cell - 1).min(ch - 1);
                for py in y0..=y1 {
                    let ro = py * cw;
                    for px in x0..=x1 {
                        let m = mask[ro + px];
                        if matches!(m, 1..=3) {
                            min_x = min_x.min(px);
                            min_y = min_y.min(py);
                            max_x = max_x.max(px);
                            max_y = max_y.max(py);
                            count += 1;
                            max_d = max_d.max(delta_map[ro + px]);
                        }
                    }
                }
                for dy in -1isize..=1 {
                    let ny = cy as isize + dy;
                    if ny < 0 || ny >= gh as isize {
                        continue;
                    }
                    for dx in -1isize..=1 {
                        let nx = cx as isize + dx;
                        if nx < 0 || nx >= gw as isize {
                            continue;
                        }
                        let ni = (ny as usize) * gw + (nx as usize);
                        if grid[ni] != 0 && vis[ni] == 0 {
                            vis[ni] = 1;
                            queue.push((nx as usize, ny as usize));
                        }
                    }
                }
            }
            if count > 0 {
                regions.push(ImageDiffRegion {
                    x: min_x as u32,
                    y: min_y as u32,
                    w: (max_x - min_x + 1) as u32,
                    h: (max_y - min_y + 1) as u32,
                    changed_pixels: count,
                    max_delta: max_d,
                });
            }
        }
    }

    let max_reg = spec.max_regions.max(1) as usize;
    if regions.len() > max_reg {
        regions.sort_by_key(|a| std::cmp::Reverse(a.changed_pixels));
        regions.truncate(max_reg);
    }
    regions.sort_by_key(|r| (r.y, r.x));

    let mse = sq_sum / (total.max(1) as f64);
    let psnr = if mse == 0.0 {
        -1.0 // signals identical / infinity cleanly over C ABI
    } else {
        10.0 * ((255.0 * 255.0) / mse).log10()
    };

    ImageDiffAnalysis {
        changed_pixels: changed,
        total_pixels: total as u64,
        changed_ratio: changed as f64 / total.max(1) as f64,
        mae: abs_sum / total.max(1) as f64,
        psnr,
        canvas_w: cw as u32,
        canvas_h: ch as u32,
        size_mismatch: left.is_some() && right.is_some() && (lw != rw || lh != rh),
        identical: changed == 0,
        regions,
        mask,
        delta_map,
    }
}

// ---------------------------------------------------------------------------
// 5-Mode Viewport Compositor & Fused Kitty Wire Output
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ImageDiffMode {
    SideBySide = 0,
    Swipe = 1,
    Onion = 2,
    Diff = 3,
    Subtract = 4,
}

impl ImageDiffMode {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Swipe,
            2 => Self::Onion,
            3 => Self::Diff,
            4 => Self::Subtract,
            _ => Self::SideBySide,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::SideBySide => "Side",
            Self::Swipe => "Swipe",
            Self::Onion => "Onion",
            Self::Diff => "Diff",
            Self::Subtract => "|A-B|",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::SideBySide => Self::Swipe,
            Self::Swipe => Self::Onion,
            Self::Onion => Self::Diff,
            Self::Diff => Self::Subtract,
            Self::Subtract => Self::SideBySide,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::SideBySide => Self::Subtract,
            Self::Swipe => Self::SideBySide,
            Self::Onion => Self::Swipe,
            Self::Diff => Self::Onion,
            Self::Subtract => Self::Diff,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ImageBackdrop {
    CheckerDark = 0,
    CheckerLight = 1,
    Black = 2,
    White = 3,
    Theme = 4,
}

impl ImageBackdrop {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::CheckerLight,
            2 => Self::Black,
            3 => Self::White,
            4 => Self::Theme,
            _ => Self::CheckerDark,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::CheckerDark => "checker-dark",
            Self::CheckerLight => "checker-light",
            Self::Black => "black",
            Self::White => "white",
            Self::Theme => "theme",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::CheckerDark => Self::CheckerLight,
            Self::CheckerLight => Self::Black,
            Self::Black => Self::White,
            Self::White => Self::Theme,
            Self::Theme => Self::CheckerDark,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ImageComposeSpec {
    pub cols: u32,
    pub rows: u32,
    pub cell_w: u32,
    pub cell_h: u32,
    pub mode: ImageDiffMode,
    pub split_pos: f32,
    pub swipe_vertical: bool,
    pub flicker_side: u8,
    pub heatmap: bool,
    pub backdrop: ImageBackdrop,
    pub onion_alpha: f32,
    pub subtract_gain: f32,
    pub anchor: ImageAnchor,
    pub show_boxes: bool,
    pub show_loupe: bool,
    pub display_p3: bool,
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
    pub active_region: Option<usize>,
    pub loupe_x: u32,
    pub loupe_y: u32,
    pub theme_bg: Rgb,
    /// When true, leave outer letterbox canvas pixels transparent (`alpha = 0`)
    /// so the terminal's native background shows through around the image.
    pub transparent_bg: bool,
    pub divider_color: Rgb,
    pub add_color: Rgb,
    pub delete_color: Rgb,
    pub change_color: Rgb,
    pub active_box_color: Rgb,
    pub inactive_box_color: Rgb,
    pub loupe_color: Rgb,
}

impl Default for ImageComposeSpec {
    fn default() -> Self {
        Self {
            cols: 40,
            rows: 20,
            cell_w: 10,
            cell_h: 20,
            mode: ImageDiffMode::SideBySide,
            split_pos: 0.5,
            swipe_vertical: false,
            flicker_side: 0,
            heatmap: false,
            backdrop: ImageBackdrop::CheckerDark,
            onion_alpha: 0.5,
            subtract_gain: 4.0,
            anchor: ImageAnchor::TopLeft,
            show_boxes: true,
            show_loupe: false,
            display_p3: false,
            zoom: 0.0,
            pan_x: 0.5,
            pan_y: 0.5,
            active_region: None,
            loupe_x: 0,
            loupe_y: 0,
            theme_bg: Rgb::new(30, 30, 46),
            transparent_bg: false,
            divider_color: Rgb::new(69, 71, 90),
            add_color: Rgb::new(166, 227, 161),
            delete_color: Rgb::new(137, 180, 250),
            change_color: Rgb::new(244, 63, 148),
            active_box_color: Rgb::new(249, 226, 175),
            inactive_box_color: Rgb::new(243, 139, 168),
            loupe_color: Rgb::new(249, 226, 175),
        }
    }
}

#[derive(Clone, Copy)]
struct FitRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: f64,
    box_x: i32,
    box_y: i32,
    box_w: i32,
    box_h: i32,
}

#[allow(clippy::too_many_arguments)]
fn fit_rect(
    box_x: i32,
    box_y: i32,
    box_w: i32,
    box_h: i32,
    cw: u32,
    ch: u32,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
) -> FitRect {
    let pad = ((box_w.min(box_h) as f64) * 0.04).clamp(4.0, 20.0) as i32;
    let aw = (box_w - pad * 2).max(1) as f64;
    let ah = (box_h - pad * 2).max(1) as f64;
    let fit_scale = (aw / cw.max(1) as f64).min(ah / ch.max(1) as f64).min(2.0);
    let scale = if zoom > 0.0 { zoom as f64 } else { fit_scale };
    let dw = ((cw as f64) * scale).round().max(1.0) as i32;
    let dh = ((ch as f64) * scale).round().max(1.0) as i32;
    let cx = box_x as f64 + box_w as f64 * 0.5 - (pan_x as f64 - 0.5) * dw as f64;
    let cy = box_y as f64 + box_h as f64 * 0.5 - (pan_y as f64 - 0.5) * dh as f64;
    FitRect {
        x: (cx - dw as f64 * 0.5).round() as i32,
        y: (cy - dh as f64 * 0.5).round() as i32,
        w: dw,
        h: dh,
        scale,
        box_x,
        box_y,
        box_w,
        box_h,
    }
}

#[inline]
fn backdrop_rgb(bd: ImageBackdrop, px: i32, py: i32, theme_bg: Rgb) -> [u8; 3] {
    match bd {
        ImageBackdrop::Black => [0, 0, 0],
        ImageBackdrop::White => [255, 255, 255],
        ImageBackdrop::Theme => [theme_bg.r, theme_bg.g, theme_bg.b],
        ImageBackdrop::CheckerLight => {
            if ((px.div_euclid(10) + py.div_euclid(10)) & 1) == 0 {
                [226, 232, 240]
            } else {
                [203, 213, 225]
            }
        }
        ImageBackdrop::CheckerDark => {
            if ((px.div_euclid(10) + py.div_euclid(10)) & 1) == 0 {
                [36, 38, 54]
            } else {
                [46, 48, 68]
            }
        }
    }
}

#[inline]
fn blend_over(p: [u8; 4], bg: [u8; 3]) -> [u8; 3] {
    if p[3] == 255 {
        [p[0], p[1], p[2]]
    } else if p[3] == 0 {
        bg
    } else {
        let a = p[3] as u16;
        let inv = 255 - a;
        [
            ((p[0] as u16 * a + bg[0] as u16 * inv + 127) / 255) as u8,
            ((p[1] as u16 * a + bg[1] as u16 * inv + 127) / 255) as u8,
            ((p[2] as u16 * a + bg[2] as u16 * inv + 127) / 255) as u8,
        ]
    }
}

#[inline]
fn sample_bilinear(
    img: Option<&DecodedImage>,
    fx: f64,
    fy: f64,
    cw: u32,
    ch: u32,
    anchor: ImageAnchor,
    nearest: bool,
) -> ([u8; 4], bool) {
    let Some(img) = img else {
        return ([0, 0, 0, 0], false);
    };
    let iw = img.width as f64;
    let ih = img.height as f64;
    let (sx, sy) = match anchor {
        ImageAnchor::TopLeft => (fx, fy),
        ImageAnchor::Center => (
            fx - ((cw as i32 - img.width as i32) / 2) as f64,
            fy - ((ch as i32 - img.height as i32) / 2) as f64,
        ),
        ImageAnchor::Scale => ((fx / cw.max(1) as f64) * iw, (fy / ch.max(1) as f64) * ih),
    };
    if sx < 0.0 || sy < 0.0 || sx >= iw || sy >= ih {
        return ([0, 0, 0, 0], false);
    }
    let w_usize = img.width as usize;
    let h_usize = img.height as usize;
    if nearest {
        let ix = (sx.floor() as usize).min(w_usize - 1);
        let iy = (sy.floor() as usize).min(h_usize - 1);
        let o = (iy * w_usize + ix) * 4;
        return (
            [img.pixels[o], img.pixels[o + 1], img.pixels[o + 2], img.pixels[o + 3]],
            true,
        );
    }
    let x0 = (sx.floor() as usize).min(w_usize - 1);
    let y0 = (sy.floor() as usize).min(h_usize - 1);
    let x1 = (x0 + 1).min(w_usize - 1);
    let y1 = (y0 + 1).min(h_usize - 1);
    let wx = (sx - x0 as f64).clamp(0.0, 1.0);
    let wy = (sy - y0 as f64).clamp(0.0, 1.0);
    let iwx = 1.0 - wx;
    let iwy = 1.0 - wy;
    let (w00, w10, w01, w11) = (iwx * iwy, wx * iwy, iwx * wy, wx * wy);
    let o00 = (y0 * w_usize + x0) * 4;
    let o10 = (y0 * w_usize + x1) * 4;
    let o01 = (y1 * w_usize + x0) * 4;
    let o11 = (y1 * w_usize + x1) * 4;
    let mut out = [0u8; 4];
    for c in 0..4 {
        let v = img.pixels[o00 + c] as f64 * w00
            + img.pixels[o10 + c] as f64 * w10
            + img.pixels[o01 + c] as f64 * w01
            + img.pixels[o11 + c] as f64 * w11;
        out[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    (out, true)
}

#[inline]
fn set_px(buf: &mut [u8], w: i32, h: i32, x: i32, y: i32, c: Rgb) {
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    let o = ((y as usize) * (w as usize) + (x as usize)) * 4;
    buf[o] = c.r;
    buf[o + 1] = c.g;
    buf[o + 2] = c.b;
    buf[o + 3] = 255;
}

#[allow(clippy::too_many_arguments)]
fn fill_rect_px(buf: &mut [u8], w: i32, h: i32, x0: i32, y0: i32, rw: i32, rh: i32, c: Rgb) {
    let xs = x0.max(0);
    let ys = y0.max(0);
    let xe = (x0 + rw - 1).min(w - 1);
    let ye = (y0 + rh - 1).min(h - 1);
    for y in ys..=ye {
        for x in xs..=xe {
            set_px(buf, w, h, x, y, c);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_rect_px(
    buf: &mut [u8],
    w: i32,
    h: i32,
    x0: i32,
    y0: i32,
    rw: i32,
    rh: i32,
    thick: i32,
    c: Rgb,
    dashed: bool,
    clip: FitRect,
) {
    if rw < 1 || rh < 1 {
        return;
    }
    let cx0 = clip.box_x.max(0);
    let cy0 = clip.box_y.max(0);
    let cx1 = (clip.box_x + clip.box_w - 1).min(w - 1);
    let cy1 = (clip.box_y + clip.box_h - 1).min(h - 1);
    let x1 = x0 + rw - 1;
    let y1 = y0 + rh - 1;
    for k in 0..thick.max(1) {
        let yt = y0 + k;
        let yb = y1 - k;
        for x in x0.max(cx0)..=x1.min(cx1) {
            if !dashed || (x.div_euclid(5) & 1) == 0 {
                if yt >= cy0 && yt <= cy1 {
                    set_px(buf, w, h, x, yt, c);
                }
                if yb >= cy0 && yb <= cy1 {
                    set_px(buf, w, h, x, yb, c);
                }
            }
        }
        let xl = x0 + k;
        let xr = x1 - k;
        for y in y0.max(cy0)..=y1.min(cy1) {
            if !dashed || (y.div_euclid(5) & 1) == 0 {
                if xl >= cx0 && xl <= cx1 {
                    set_px(buf, w, h, xl, y, c);
                }
                if xr >= cx0 && xr <= cx1 {
                    set_px(buf, w, h, xr, y, c);
                }
            }
        }
    }
}

fn draw_boxes(
    buf: &mut [u8],
    w: i32,
    h: i32,
    diff: Option<&ImageDiffAnalysis>,
    rect: FitRect,
    spec: &ImageComposeSpec,
) {
    let Some(diff) = diff else { return };
    if !spec.show_boxes || diff.regions.is_empty() {
        return;
    }
    for (idx, rg) in diff.regions.iter().enumerate() {
        let is_act = spec.active_region == Some(idx);
        let bx = (rect.x as f64 + rg.x as f64 * rect.scale).floor() as i32 - 2;
        let by = (rect.y as f64 + rg.y as f64 * rect.scale).floor() as i32 - 2;
        let bw = ((rg.w as f64 * rect.scale).round() as i32 + 4).max(4);
        let bh = ((rg.h as f64 * rect.scale).round() as i32 + 4).max(4);
        stroke_rect_px(
            buf,
            w,
            h,
            bx,
            by,
            bw,
            bh,
            if is_act { 3 } else { 1 },
            if is_act {
                spec.active_box_color
            } else {
                spec.inactive_box_color
            },
            !is_act,
            rect,
        );
    }
}

fn draw_loupe(buf: &mut [u8], w: i32, h: i32, rect: FitRect, spec: &ImageComposeSpec) {
    if !spec.show_loupe {
        return;
    }
    let lx = (rect.x as f64 + (spec.loupe_x as f64 + 0.5) * rect.scale).floor() as i32;
    let ly = (rect.y as f64 + (spec.loupe_y as f64 + 0.5) * rect.scale).floor() as i32;
    let cx0 = rect.box_x.max(rect.x).max(0);
    let cy0 = rect.box_y.max(rect.y).max(0);
    let cx1 = (rect.box_x + rect.box_w - 1).min(rect.x + rect.w - 1).min(w - 1);
    let cy1 = (rect.box_y + rect.box_h - 1).min(rect.y + rect.h - 1).min(h - 1);
    if lx < cx0 || lx > cx1 || ly < cy0 || ly > cy1 {
        return;
    }
    for x in cx0..=cx1 {
        if (x - lx).abs() > 6 {
            set_px(buf, w, h, x, ly, spec.loupe_color);
        }
    }
    for y in cy0..=cy1 {
        if (y - ly).abs() > 6 {
            set_px(buf, w, h, lx, y, spec.loupe_color);
        }
    }
    stroke_rect_px(buf, w, h, lx - 6, ly - 6, 13, 13, 2, spec.loupe_color, false, rect);
}

#[inline]
fn heatmap_rgb(t: f32) -> [u8; 3] {
    let t = (t * 2.2).clamp(0.0, 1.0);
    if t < 0.5 {
        let u = t * 2.0;
        [
            (56.0 + u * 193.0).round() as u8,
            (189.0 + u * 37.0).round() as u8,
            (248.0 - u * 148.0).round() as u8,
        ]
    } else {
        let u = (t - 0.5) * 2.0;
        [
            (249.0 - u * 6.0).round() as u8,
            (226.0 - u * 162.0).round() as u8,
            (100.0 + u * 12.0).round() as u8,
        ]
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_side_pane(
    buf: &mut [u8],
    w: i32,
    h: i32,
    img: Option<&DecodedImage>,
    rect: FitRect,
    cw: u32,
    ch: u32,
    spec: &ImageComposeSpec,
) {
    let x0 = rect.box_x.max(rect.x).max(0);
    let y0 = rect.box_y.max(rect.y).max(0);
    let x1 = (rect.box_x + rect.box_w - 1).min(rect.x + rect.w - 1).min(w - 1);
    let y1 = (rect.box_y + rect.box_h - 1).min(rect.y + rect.h - 1).min(h - 1);
    let inv_scale = 1.0 / rect.scale;
    let nearest = rect.scale >= 2.0;
    for py in y0..=y1 {
        let fy = (py - rect.y) as f64 * inv_scale + 0.5 * inv_scale - 0.5;
        let ro = (py as usize) * (w as usize);
        for px in x0..=x1 {
            let bg = backdrop_rgb(spec.backdrop, px - rect.x, py - rect.y, spec.theme_bg);
            let o = (ro + px as usize) * 4;
            let rgb = if img.is_none() {
                if ((px - rect.x + py - rect.y).rem_euclid(12)) < 2 {
                    [56, 58, 78]
                } else {
                    [24, 24, 37]
                }
            } else {
                let fx = (px - rect.x) as f64 * inv_scale + 0.5 * inv_scale - 0.5;
                let (p, ok) = sample_bilinear(img, fx, fy, cw, ch, spec.anchor, nearest);
                if !ok {
                    if ((px - rect.x + py - rect.y).rem_euclid(10)) < 2 {
                        [92, 46, 66]
                    } else {
                        bg
                    }
                } else {
                    blend_over(p, bg)
                }
            };
            buf[o] = rgb[0];
            buf[o + 1] = rgb[1];
            buf[o + 2] = rgb[2];
            buf[o + 3] = 255;
        }
    }
    stroke_rect_px(buf, w, h, rect.x, rect.y, rect.w, rect.h, 1, spec.divider_color, false, rect);
}

pub fn compose_image_diff(
    left: Option<&DecodedImage>,
    right: Option<&DecodedImage>,
    diff: Option<&ImageDiffAnalysis>,
    spec: &ImageComposeSpec,
) -> RgbaImage {
    let w = (spec.cols.max(1) * spec.cell_w.max(1)) as i32;
    let h = (spec.rows.max(1) * spec.cell_h.max(1)) as i32;
    let cw = diff
        .map(|d| d.canvas_w)
        .unwrap_or_else(|| left.map_or(0, |i| i.width).max(right.map_or(0, |i| i.width)).max(1));
    let ch = diff
        .map(|d| d.canvas_h)
        .unwrap_or_else(|| left.map_or(0, |i| i.height).max(right.map_or(0, |i| i.height)).max(1));

    let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
    if !spec.transparent_bg {
        for px in buf.chunks_exact_mut(4) {
            px[0] = spec.theme_bg.r;
            px[1] = spec.theme_bg.g;
            px[2] = spec.theme_bg.b;
            px[3] = 255;
        }
    }

    if spec.mode == ImageDiffMode::SideBySide {
        let half = w / 2;
        let rl = fit_rect(0, 0, half - 1, h, cw, ch, spec.zoom, spec.pan_x, spec.pan_y);
        let rr = fit_rect(half + 1, 0, w - half - 1, h, cw, ch, spec.zoom, spec.pan_x, spec.pan_y);
        paint_side_pane(&mut buf, w, h, left, rl, cw, ch, spec);
        paint_side_pane(&mut buf, w, h, right, rr, cw, ch, spec);
        fill_rect_px(&mut buf, w, h, half - 1, 0, 2, h, spec.divider_color);
        if left.is_some() {
            draw_boxes(&mut buf, w, h, diff, rl, spec);
            draw_loupe(&mut buf, w, h, rl, spec);
        }
        if right.is_some() {
            draw_boxes(&mut buf, w, h, diff, rr, spec);
            draw_loupe(&mut buf, w, h, rr, spec);
        }
    } else {
        let rect = fit_rect(0, 0, w, h, cw, ch, spec.zoom, spec.pan_x, spec.pan_y);
        let x0 = rect.x.max(0);
        let y0 = rect.y.max(0);
        let x1 = (rect.x + rect.w - 1).min(w - 1);
        let y1 = (rect.y + rect.h - 1).min(h - 1);
        let inv_scale = 1.0 / rect.scale;
        let nearest = rect.scale >= 2.0;
        let split_pos = spec.split_pos.clamp(0.0, 1.0) as f64;
        let split_x = (rect.x as f64 + rect.w as f64 * split_pos).round() as i32;
        let split_y = (rect.y as f64 + rect.h as f64 * split_pos).round() as i32;
        let onion_a = spec.onion_alpha.clamp(0.0, 1.0) as f64;
        let gain = spec.subtract_gain.max(1.0) as f64;

        for py in y0..=y1 {
            let fy = (py - rect.y) as f64 * inv_scale + 0.5 * inv_scale - 0.5;
            let iy = (fy.floor() as i32).clamp(0, ch as i32 - 1) as usize;
            let ro = (py as usize) * (w as usize);
            let iro = iy * (cw as usize);
            for px in x0..=x1 {
                let fx = (px - rect.x) as f64 * inv_scale + 0.5 * inv_scale - 0.5;
                let ix = (fx.floor() as i32).clamp(0, cw as i32 - 1) as usize;
                let bg = backdrop_rgb(spec.backdrop, px - rect.x, py - rect.y, spec.theme_bg);
                let o = (ro + px as usize) * 4;
                let rgb = match spec.mode {
                    ImageDiffMode::Swipe => {
                        let use_left = if spec.swipe_vertical {
                            py < split_y
                        } else {
                            px < split_x
                        };
                        let src = if use_left { left } else { right };
                        if src.is_none() {
                            if ((px - rect.x + py - rect.y).rem_euclid(12)) < 2 {
                                [56, 58, 78]
                            } else {
                                [24, 24, 37]
                            }
                        } else {
                            let (p, ok) = sample_bilinear(src, fx, fy, cw, ch, spec.anchor, nearest);
                            if !ok {
                                if ((px - rect.x + py - rect.y).rem_euclid(10)) < 2 {
                                    [92, 46, 66]
                                } else {
                                    bg
                                }
                            } else {
                                blend_over(p, bg)
                            }
                        }
                    }
                    ImageDiffMode::Onion => match spec.flicker_side {
                        1 => {
                            let (p, ok) = sample_bilinear(left, fx, fy, cw, ch, spec.anchor, nearest);
                            if ok { blend_over(p, bg) } else { bg }
                        }
                        2 => {
                            let (p, ok) = sample_bilinear(right, fx, fy, cw, ch, spec.anchor, nearest);
                            if ok { blend_over(p, bg) } else { bg }
                        }
                        _ => {
                            let (p1, ok1) = sample_bilinear(left, fx, fy, cw, ch, spec.anchor, nearest);
                            let (p2, ok2) = sample_bilinear(right, fx, fy, cw, ch, spec.anchor, nearest);
                            let l = if ok1 { blend_over(p1, bg) } else { bg };
                            let r = if ok2 { blend_over(p2, bg) } else { bg };
                            let inv = 1.0 - onion_a;
                            [
                                (l[0] as f64 * inv + r[0] as f64 * onion_a).round() as u8,
                                (l[1] as f64 * inv + r[1] as f64 * onion_a).round() as u8,
                                (l[2] as f64 * inv + r[2] as f64 * onion_a).round() as u8,
                            ]
                        }
                    },
                    ImageDiffMode::Diff => {
                        let p = iro + ix;
                        let m = diff.and_then(|d| d.mask.get(p).copied()).unwrap_or(0);
                        if m == 0 || m == 4 {
                            let (p1, ok1) = sample_bilinear(left.or(right), fx, fy, cw, ch, spec.anchor, nearest);
                            if ok1 {
                                let lum = ((0.299 * p1[0] as f64 + 0.587 * p1[1] as f64 + 0.114 * p1[2] as f64) * 0.38).round() as u8;
                                blend_over([lum, lum, lum, ((p1[3] as f64) * 0.72) as u8], bg)
                            } else {
                                bg
                            }
                        } else if spec.heatmap {
                            let dv = diff.and_then(|d| d.delta_map.get(p).copied()).unwrap_or(0.5);
                            heatmap_rgb(dv)
                        } else if m == 2 {
                            [spec.add_color.r, spec.add_color.g, spec.add_color.b]
                        } else if m == 3 {
                            [spec.delete_color.r, spec.delete_color.g, spec.delete_color.b]
                        } else {
                            [spec.change_color.r, spec.change_color.g, spec.change_color.b]
                        }
                    }
                    ImageDiffMode::Subtract => {
                        let (p1, ok1) = sample_bilinear(left, fx, fy, cw, ch, spec.anchor, nearest);
                        let (p2, ok2) = sample_bilinear(right, fx, fy, cw, ch, spec.anchor, nearest);
                        if !ok1 && !ok2 {
                            bg
                        } else {
                            let dr = ((p1[0] as i32 - p2[0] as i32).abs() as f64 * gain).min(255.0) as u8;
                            let dg = ((p1[1] as i32 - p2[1] as i32).abs() as f64 * gain).min(255.0) as u8;
                            let db = ((p1[2] as i32 - p2[2] as i32).abs() as f64 * gain).min(255.0) as u8;
                            let da = ((p1[3] as i32 - p2[3] as i32).abs() as f64 * gain).min(255.0) as u8;
                            [dr.max(((da as f64) * 0.6) as u8), dg, db.max(da)]
                        }
                    }
                    ImageDiffMode::SideBySide => bg,
                };
                buf[o] = rgb[0];
                buf[o + 1] = rgb[1];
                buf[o + 2] = rgb[2];
                buf[o + 3] = 255;
            }
        }

        if spec.mode == ImageDiffMode::Swipe {
            let cc = spec.active_box_color;
            if spec.swipe_vertical {
                fill_rect_px(&mut buf, w, h, x0, split_y - 1, x1 - x0 + 1, 2, cc);
                let hx = (x0 + x1) / 2;
                fill_rect_px(&mut buf, w, h, hx - 12, split_y - 6, 25, 13, cc);
            } else {
                fill_rect_px(&mut buf, w, h, split_x - 1, y0, 2, y1 - y0 + 1, cc);
                let hy = (y0 + y1) / 2;
                fill_rect_px(&mut buf, w, h, split_x - 6, hy - 12, 13, 25, cc);
            }
        }

        draw_boxes(&mut buf, w, h, diff, rect, spec);
        draw_loupe(&mut buf, w, h, rect, spec);
        stroke_rect_px(&mut buf, w, h, rect.x, rect.y, rect.w, rect.h, 1, spec.divider_color, false, rect);
    }

    if spec.display_p3 {
        for px in buf.chunks_exact_mut(4) {
            let p3 = srgb_to_display_p3(Rgb::new(px[0], px[1], px[2]));
            px[0] = p3.r;
            px[1] = p3.g;
            px[2] = p3.b;
        }
    }

    RgbaImage {
        width: w as u32,
        height: h as u32,
        pixels: buf,
    }
}

/// Fused native Kitty wire encoder: composites viewport RGBA -> optional zlib
/// compression -> chunked base64 -> optional tmux DCS passthrough.
pub fn compose_image_diff_kitty(
    left: Option<&DecodedImage>,
    right: Option<&DecodedImage>,
    diff: Option<&ImageDiffAnalysis>,
    spec: &ImageComposeSpec,
    image_id: u32,
    compress: bool,
    tmux_wrap: bool,
) -> (String, u32, u32) {
    let img = compose_image_diff(left, right, diff, spec);
    let (payload, compressed) = if compress {
        let z = zlib::compress_zlib(&img.pixels);
        if z.len() < img.pixels.len() {
            (z, true)
        } else {
            (img.pixels.clone(), false)
        }
    } else {
        (img.pixels.clone(), false)
    };
    let opts = TransmitOptions::direct(
        image_id,
        img.width,
        img.height,
        spec.cols,
        spec.rows,
        &payload,
        compressed,
    );
    let chunks = kitty::transmit_virtual(&opts);
    let wire = if tmux_wrap {
        kitty::wrap_tmux_all(&chunks)
    } else {
        chunks.concat()
    };
    (wire, img.width, img.height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zlib::{compress_zlib, decompress_zlib, encode_png};

    fn solid_rgba(w: u32, h: u32, c: [u8; 4]) -> DecodedImage {
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for px in pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&c);
        }
        DecodedImage {
            width: w,
            height: h,
            orig_width: w,
            orig_height: h,
            format: ImageFormat::Png,
            has_alpha: c[3] < 255,
            pixels,
        }
    }

    #[test]
    fn zlib_roundtrip_and_png_decode() {
        let raw: Vec<u8> = (0..4096).map(|i| ((i * 31) ^ (i >> 3)) as u8).collect();
        let compressed = compress_zlib(&raw);
        let decompressed = decompress_zlib(&compressed).expect("zlib inflate");
        assert_eq!(decompressed, raw);

        let mut img = solid_rgba(32, 24, [18, 42, 99, 255]);
        img.pixels[0..4].copy_from_slice(&[250, 12, 34, 200]);
        let png = encode_png(&RgbaImage {
            width: img.width,
            height: img.height,
            pixels: img.pixels.clone(),
        });
        assert_eq!(detect_format_bytes(&png), ImageFormat::Png);
        let decoded = decode_png(&png, 0).expect("decode_png");
        assert_eq!(decoded.width, 32);
        assert_eq!(decoded.height, 24);
        assert_eq!(&decoded.pixels[0..4], &[250, 12, 34, 200]);
        assert_eq!(&decoded.pixels[4..8], &[18, 42, 99, 255]);
    }

    #[test]
    fn analyze_diff_clusters_and_size_mismatch() {
        let a = solid_rgba(64, 48, [40, 40, 40, 255]);
        let mut b = a.clone();
        // Two separated modified patches -> 2 Image Hunks.
        for y in 2..10 {
            for x in 2..10 {
                let o = ((y * 64 + x) * 4) as usize;
                b.pixels[o..o + 4].copy_from_slice(&[240, 20, 60, 255]);
            }
        }
        for y in 36..44 {
            for x in 50..58 {
                let o = ((y * 64 + x) * 4) as usize;
                b.pixels[o..o + 4].copy_from_slice(&[20, 220, 110, 255]);
            }
        }

        let spec = ImageDiffSpec::default();
        let identical = analyze_image_diff(Some(&a), Some(&a), &spec);
        assert!(identical.identical);
        assert_eq!(identical.changed_pixels, 0);
        assert!(identical.regions.is_empty());

        let diff = analyze_image_diff(Some(&a), Some(&b), &spec);
        assert!(!diff.identical);
        assert!(!diff.size_mismatch);
        assert_eq!(diff.regions.len(), 2);
        assert!(diff.changed_pixels >= 120);
        assert!(diff.psnr > 0.0 && diff.psnr < 40.0);

        let bigger = solid_rgba(80, 60, [40, 40, 40, 255]);
        let mm = analyze_image_diff(Some(&a), Some(&bigger), &spec);
        assert!(mm.size_mismatch);
        assert_eq!(mm.canvas_w, 80);
        assert_eq!(mm.canvas_h, 60);
    }

    #[test]
    fn compose_all_modes_and_swipe_split() {
        let a = solid_rgba(32, 32, [220, 20, 20, 255]);
        let b = solid_rgba(32, 32, [20, 40, 220, 255]);
        let diff = analyze_image_diff(Some(&a), Some(&b), &ImageDiffSpec::default());

        for mode in [
            ImageDiffMode::SideBySide,
            ImageDiffMode::Swipe,
            ImageDiffMode::Onion,
            ImageDiffMode::Diff,
            ImageDiffMode::Subtract,
        ] {
            let spec = ImageComposeSpec {
                cols: 20,
                rows: 10,
                cell_w: 8,
                cell_h: 16,
                mode,
                ..ImageComposeSpec::default()
            };
            let out = compose_image_diff(Some(&a), Some(&b), Some(&diff), &spec);
            assert_eq!(out.width, 160);
            assert_eq!(out.height, 160);
            assert_eq!(out.pixels.len(), (160 * 160 * 4) as usize);

            if mode == ImageDiffMode::Swipe {
                // Left half should be red-dominant, right half blue-dominant.
                let y = 80usize;
                let left_o = (y * 160 + 50) * 4;
                let right_o = (y * 160 + 110) * 4;
                assert!(out.pixels[left_o] > out.pixels[left_o + 2]);
                assert!(out.pixels[right_o + 2] > out.pixels[right_o]);
            }
        }

        let spec = ImageComposeSpec {
            cols: 12,
            rows: 6,
            cell_w: 8,
            cell_h: 16,
            mode: ImageDiffMode::Swipe,
            ..ImageComposeSpec::default()
        };
        let (wire, pw, ph) =
            compose_image_diff_kitty(Some(&a), Some(&b), Some(&diff), &spec, 0x444219, true, false);
        assert_eq!(pw, 96);
        assert_eq!(ph, 96);
        assert!(wire.contains("U=1"));
        assert!(wire.contains("i=4473369"));
    }
}
