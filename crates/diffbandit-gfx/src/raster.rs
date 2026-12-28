//! Anti-aliased cubic bezier ribbon rasterizer.
//!
//! Produces byte-identical RGBA output to `lua/diffbandit/kitty/raster.lua`:
//! each ribbon edge is IntelliJ's divider curve (`DiffDrawUtil.makeCurve`)
//! with `c = 0.3`, 4x horizontal sub-sampling, exact vertical pixel coverage,
//! slope-compensated active borders, and underline-aligned insertion lines.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use diffbandit_diff::HunkKind;

use crate::color::{blend_over, Rgb, RibbonPalette};
use crate::curves::{CellSize, Ribbon, CTRL_PROXIMITY_X, INTELLIJ_LINE_PX};

const SUBSAMPLES: usize = 4;

/// Rendered RGBA image buffer (`width * height * 4` bytes, straight alpha).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    pub fn new_transparent(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0u8; (width as usize) * (height as usize) * 4],
        }
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || self.pixels.is_empty()
    }
}

/// Insertion-line tuning in fractions of the terminal line height (`cell_h`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InsertionLineSpec {
    pub thickness: f64,
    pub offset: f64,
}

impl Default for InsertionLineSpec {
    fn default() -> Self {
        Self {
            thickness: 1.0 / 18.0,
            offset: 1.0 / 18.0,
        }
    }
}

/// Full specification for [`render_ribbons`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderSpec {
    pub cols: u32,
    pub rows: u32,
    pub cell: CellSize,
    /// Optional explicit pixel X start of the curved region (defaults to centered).
    pub curve_x0: Option<f64>,
    /// Optional explicit pixel width of the curved region (defaults to full image width).
    pub curve_w: Option<f64>,
    pub palette: RibbonPalette,
    /// Optional minimum band thickness in device pixels.
    pub min_px: Option<f64>,
    /// Optional active-chunk edge stroke width in device pixels.
    pub border_px: Option<f64>,
    pub insertion_line: InsertionLineSpec,
}

impl RenderSpec {
    pub fn new(cols: u32, rows: u32, cell: CellSize, palette: RibbonPalette) -> Self {
        Self {
            cols,
            rows,
            cell,
            curve_x0: None,
            curve_w: None,
            palette,
            min_px: None,
            border_px: None,
            insertion_line: InsertionLineSpec::default(),
        }
    }
}

/// Precomputed horizontal sub-sample curve progress `S` and slope `dS/dx`.
#[derive(Debug, Clone)]
pub struct CurveShape {
    pub s: Vec<f64>,
    pub d: Vec<f64>,
}

#[inline]
fn bezier_x(t: f64, c: f64) -> f64 {
    let u = 1.0 - t;
    3.0 * c * u * u * t + 3.0 * (1.0 - c) * u * t * t + t * t * t
}

#[inline]
fn bezier_dx(t: f64, c: f64) -> f64 {
    let u = 1.0 - t;
    3.0 * c * (u * u - 2.0 * t * u) + 3.0 * (1.0 - c) * (2.0 * t * u - t * t) + 3.0 * t * t
}

#[derive(Hash, PartialEq, Eq)]
struct ShapeKey {
    width: u32,
    x0_bits: u64,
    cw_bits: u64,
}

static SHAPE_CACHE: OnceLock<Mutex<HashMap<ShapeKey, Arc<CurveShape>>>> = OnceLock::new();

/// Compute (or fetch cached) curve shape tables for a `width`-px image whose
/// curve occupies `[x0, x0 + cw)` px.
pub fn curve_shape(width: u32, x0: f64, cw: f64) -> Arc<CurveShape> {
    let key = ShapeKey {
        width,
        x0_bits: x0.to_bits(),
        cw_bits: cw.to_bits(),
    };
    let cache = SHAPE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(&key) {
            return Arc::clone(hit);
        }
    }

    let c = CTRL_PROXIMITY_X;
    let n = (width as usize) * SUBSAMPLES;
    let mut s = vec![0.0; n];
    let mut d = vec![0.0; n];

    for i in 0..n {
        let u = ((i as f64 + 0.5) / SUBSAMPLES as f64 - x0) / cw;
        if u <= 0.0 {
            s[i] = 0.0;
            d[i] = 0.0;
        } else if u >= 1.0 {
            s[i] = 1.0;
            d[i] = 0.0;
        } else {
            let mut lo = 0.0;
            let mut hi = 1.0;
            for _ in 0..40 {
                let mid = (lo + hi) * 0.5;
                if bezier_x(mid, c) < u {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            let t = (lo + hi) * 0.5;
            s[i] = 3.0 * t * t - 2.0 * t * t * t;
            let dxdt = bezier_dx(t, c) * cw;
            d[i] = if dxdt > 1e-9 {
                (6.0 * t - 6.0 * t * t) / dxdt
            } else {
                0.0
            };
        }
    }

    let built = Arc::new(CurveShape { s, d });
    if let Ok(mut guard) = cache.lock() {
        guard.insert(key, Arc::clone(&built));
    }
    built
}

#[inline]
fn thicken(top: f64, bot: f64, thick: f64) -> (f64, f64) {
    if bot - top >= thick {
        return (top, bot);
    }
    let mid = (top + bot) * 0.5;
    (mid - thick * 0.5, mid + thick * 0.5)
}

#[derive(Clone, Copy)]
struct InsertionPx {
    thickness: f64,
    offset: f64,
}

#[inline]
fn side_extent(top: f64, bot: f64, ch: f64, line: InsertionPx) -> (f64, f64) {
    if bot > top {
        return (top * ch, bot * ch);
    }
    let b = top * ch - line.offset;
    (b - line.thickness, b)
}

#[allow(clippy::too_many_arguments)]
fn fill_ribbon(
    buf: &mut [u8],
    w: usize,
    h: usize,
    shape: &CurveShape,
    ribbon: &Ribbon,
    ch: f64,
    left_color: Rgb,
    right_color: Rgb,
    min_px: f64,
    line: InsertionPx,
) {
    let (lt0, lb0) = side_extent(ribbon.lt, ribbon.lb, ch, line);
    let (rt0, rb0) = side_extent(ribbon.rt, ribbon.rb, ch, line);
    let (lt, lb) = thicken(lt0, lb0, min_px);
    let (rt, rb) = thicken(rt0, rb0, min_px);
    let dt = rt - lt;
    let db = rb - lb;
    let h_f = h as f64;
    let alpha_scale = (ribbon.alpha as f64).clamp(0.0, 1.0);
    if alpha_scale <= 0.0 {
        return;
    }
    let opaque = alpha_scale >= 0.999;
    let mut tops = [0.0f64; SUBSAMPLES];
    let mut bots = [0.0f64; SUBSAMPLES];
    let has_gradient = left_color != right_color;

    for x in 0..w {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let mut max_top = f64::NEG_INFINITY;
        let mut min_bot = f64::INFINITY;
        let base = x * SUBSAMPLES;
        let mut s_sum = 0.0;
        for k in 0..SUBSAMPLES {
            let s = shape.s[base + k];
            s_sum += s;
            let (top, bot) = thicken(lt + dt * s, lb + db * s, min_px);
            tops[k] = top;
            bots[k] = bot;
            if top < lo {
                lo = top;
            }
            if bot > hi {
                hi = bot;
            }
            if top > max_top {
                max_top = top;
            }
            if bot < min_bot {
                min_bot = bot;
            }
        }
        let col_color = if has_gradient {
            left_color.mix(right_color, s_sum / SUBSAMPLES as f64)
        } else {
            left_color
        };
        if hi > 0.0 && lo < h_f {
            let full_lo = max_top.ceil() as isize;
            let full_hi = min_bot.floor() as isize - 1;
            let y0 = (lo.floor() as isize).max(0) as usize;
            let y1 = ((hi.ceil() as isize) - 1).min(h as isize - 1);
            if y1 < y0 as isize {
                continue;
            }
            let y1_u = y1 as usize;
            let solid_start = (full_lo.max(y0 as isize) as usize).min(y1_u + 1);
            let solid_end = full_hi.min(y1).max(-1);
            let row_stride = w * 4;
            let solid_px = [col_color.r, col_color.g, col_color.b, 255];

            let top_end = if solid_end >= solid_start as isize {
                solid_start
            } else {
                y1_u + 1
            };
            for py in y0..top_end {
                let py_f = py as f64;
                let py1_f = (py + 1) as f64;
                let mut sum = 0.0;
                for k in 0..SUBSAMPLES {
                    let span = bots[k].min(py1_f) - tops[k].max(py_f);
                    if span > 0.0 {
                        sum += span;
                    }
                }
                blend_over(
                    buf,
                    py * row_stride + x * 4,
                    col_color,
                    (sum / SUBSAMPLES as f64) * alpha_scale,
                );
            }
            if solid_end >= solid_start as isize {
                let se = solid_end as usize;
                let mut off = solid_start * row_stride + x * 4;
                if opaque {
                    for _ in solid_start..=se {
                        buf[off..off + 4].copy_from_slice(&solid_px);
                        off += row_stride;
                    }
                } else {
                    for _ in solid_start..=se {
                        blend_over(buf, off, col_color, alpha_scale);
                        off += row_stride;
                    }
                }
                for py in (se + 1)..=y1_u {
                    let py_f = py as f64;
                    let py1_f = (py + 1) as f64;
                    let mut sum = 0.0;
                    for k in 0..SUBSAMPLES {
                        let span = bots[k].min(py1_f) - tops[k].max(py_f);
                        if span > 0.0 {
                            sum += span;
                        }
                    }
                    blend_over(
                        buf,
                        py * row_stride + x * 4,
                        col_color,
                        (sum / SUBSAMPLES as f64) * alpha_scale,
                    );
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_edge(
    buf: &mut [u8],
    w: usize,
    h: usize,
    shape: &CurveShape,
    y1: f64,
    y2: f64,
    color: Rgb,
    thick: f64,
) {
    let dy = y2 - y1;
    let h_f = h as f64;
    let half_base = thick * 0.5;
    let mut tops = [0.0f64; SUBSAMPLES];
    let mut bots = [0.0f64; SUBSAMPLES];

    for x in 0..w {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let base = x * SUBSAMPLES;
        for k in 0..SUBSAMPLES {
            let idx = base + k;
            let e = y1 + dy * shape.s[idx];
            let slope = dy * shape.d[idx];
            let half = half_base * (1.0 + slope * slope).sqrt();
            tops[k] = e - half;
            bots[k] = e + half;
            if tops[k] < lo {
                lo = tops[k];
            }
            if bots[k] > hi {
                hi = bots[k];
            }
        }
        if hi > 0.0 && lo < h_f {
            let y0 = (lo.floor() as isize).max(0) as usize;
            let y1_px = ((hi.ceil() as isize) - 1).min(h as isize - 1);
            if y1_px < y0 as isize {
                continue;
            }
            for py in y0..=(y1_px as usize) {
                let py_f = py as f64;
                let py1_f = (py + 1) as f64;
                let mut sum = 0.0;
                for k in 0..SUBSAMPLES {
                    let span = bots[k].min(py1_f) - tops[k].max(py_f);
                    if span > 0.0 {
                        sum += span;
                    }
                }
                blend_over(buf, (py * w + x) * 4, color, sum / SUBSAMPLES as f64);
            }
        }
    }
}

/// Rasterize `ribbons` into a reusable caller-owned RGBA buffer `pixels`,
/// clearing and resizing it to `width * height * 4` bytes. Reusing `pixels`
/// across frames avoids repeated large-allocation page faults.
pub fn render_ribbons_into(ribbons: &[Ribbon], spec: &RenderSpec, pixels: &mut Vec<u8>) -> (u32, u32) {
    let w = spec.cols * spec.cell.w;
    let h = spec.rows * spec.cell.h;
    let needed = (w as usize) * (h as usize) * 4;
    pixels.clear();
    pixels.resize(needed, 0);
    if w == 0 || h == 0 {
        return (w, h);
    }

    let w_f = w as f64;
    let ch = spec.cell.h as f64;
    let curve_w = spec.curve_w.map_or(w_f, |cw| cw.min(w_f));
    let curve_x0 = spec.curve_x0.unwrap_or((w_f - curve_w) * 0.5);
    let shape = curve_shape(w, curve_x0, curve_w);

    let logical = ch / INTELLIJ_LINE_PX;
    let line = InsertionPx {
        thickness: (spec.insertion_line.thickness * ch).max(1.0),
        offset: spec.insertion_line.offset * ch,
    };
    let min_px = spec.min_px.unwrap_or(line.thickness);
    let border_px = spec.border_px.unwrap_or(logical.max(1.0));

    let wu = w as usize;
    let hu = h as usize;

    for ribbon in ribbons {
        let mut colors = if ribbon.is_move {
            spec.palette.moved
        } else {
            match ribbon.kind {
                HunkKind::Add => spec.palette.add,
                HunkKind::Delete => spec.palette.delete,
                HunkKind::Change => spec.palette.change,
            }
        };
        if let Some(fill) = ribbon.custom_fill {
            colors.fill = fill;
        }
        let left_is_ins = ribbon.lb <= ribbon.lt;
        let right_is_ins = ribbon.rb <= ribbon.rt;
        let left_color = if left_is_ins {
            colors.insertion.unwrap_or(colors.fill)
        } else {
            colors.fill
        };
        let right_color = if right_is_ins {
            colors.insertion.unwrap_or(colors.fill)
        } else {
            colors.fill
        };
        fill_ribbon(
            pixels,
            wu,
            hu,
            &shape,
            ribbon,
            ch,
            left_color,
            right_color,
            min_px,
            line,
        );
        if ribbon.active {
            if let Some(border) = colors.border {
                let (lt_px, lb_px) = side_extent(ribbon.lt, ribbon.lb, ch, line);
                let (rt_px, rb_px) = side_extent(ribbon.rt, ribbon.rb, ch, line);
                stroke_edge(
                    pixels,
                    wu,
                    hu,
                    &shape,
                    lt_px,
                    rt_px,
                    border,
                    border_px,
                );
                stroke_edge(
                    pixels,
                    wu,
                    hu,
                    &shape,
                    lb_px,
                    rb_px,
                    border,
                    border_px,
                );
            }
        }
    }

    (w, h)
}

/// Rasterize `ribbons` into a straight-alpha RGBA image according to `spec`.
pub fn render_ribbons(ribbons: &[Ribbon], spec: &RenderSpec) -> RgbaImage {
    let mut pixels = Vec::new();
    let (width, height) = render_ribbons_into(ribbons, spec, &mut pixels);
    RgbaImage {
        width,
        height,
        pixels,
    }
}
