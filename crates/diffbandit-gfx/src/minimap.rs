//! Pixel-resolution overview minimap rasterizer (Kitty Graphics).
//!
//! Renders an entire document's diff topology at sub-cell pixel precision in
//! 1–2 terminal columns: semantic add/delete/change/conflict marks, active
//! hunk emphasis, a translucent viewport thumb, and a crisp cursor indicator.

use diffbandit_diff::{Hunk, HunkKind};

use crate::color::{blend_over, ImageColorspace, Rgb};
use crate::curves::CellSize;
use crate::raster::RgbaImage;

/// Which side of a two-way diff a minimap represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinimapSide {
    Left,
    Right,
    Both,
}

/// One semantic line-range mark on the minimap (1-based inclusive lines).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MinimapMark {
    pub kind: HunkKind,
    /// 1-based first line (or anchor line when `count == 0`).
    pub start_line: usize,
    pub line_count: usize,
    pub active: bool,
}

/// Visual color palette for the pixel-resolution overview minimap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MinimapPalette {
    /// Optional opaque/tinted track background (`None` = transparent).
    pub track_bg: Option<Rgb>,
    pub add: Rgb,
    pub delete: Rgb,
    pub change: Rgb,
    /// Accent color for active hunk marks (defaults to brighter semantic tint).
    pub active_border: Rgb,
    /// Translucent viewport scrollbar thumb fill.
    pub viewport_fill: Rgb,
    /// Crisp 1px viewport scrollbar thumb border.
    pub viewport_border: Rgb,
    /// Cursor line indicator color.
    pub cursor: Rgb,
}

impl MinimapPalette {
    pub const fn dark_default() -> Self {
        Self {
            track_bg: None,
            add: Rgb::from_hex(0xa6e3a1),
            delete: Rgb::from_hex(0xf38ba8),
            change: Rgb::from_hex(0x89b4fa),
            active_border: Rgb::from_hex(0xf9e2af),
            viewport_fill: Rgb::from_hex(0xcdd6f4),
            viewport_border: Rgb::from_hex(0x7f849c),
            cursor: Rgb::from_hex(0xf5e0dc),
        }
    }

    pub const fn light_default() -> Self {
        Self {
            track_bg: None,
            add: Rgb::from_hex(0x1a7f37),
            delete: Rgb::from_hex(0xcf222e),
            change: Rgb::from_hex(0x0969da),
            active_border: Rgb::from_hex(0x9a6700),
            viewport_fill: Rgb::from_hex(0x1f2328),
            viewport_border: Rgb::from_hex(0x6e7781),
            cursor: Rgb::from_hex(0x9a6700),
        }
    }

    pub fn convert(self, cs: ImageColorspace) -> Self {
        match cs {
            ImageColorspace::Srgb => self,
            ImageColorspace::DisplayP3 => Self {
                track_bg: self.track_bg.map(Rgb::to_display_p3),
                add: self.add.to_display_p3(),
                delete: self.delete.to_display_p3(),
                change: self.change.to_display_p3(),
                active_border: self.active_border.to_display_p3(),
                viewport_fill: self.viewport_fill.to_display_p3(),
                viewport_border: self.viewport_border.to_display_p3(),
                cursor: self.cursor.to_display_p3(),
            },
        }
    }
}

/// Parameters for [`render_minimap`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinimapSpec {
    pub cols: u32,
    pub rows: u32,
    pub cell: CellSize,
    /// Total lines in the document (>= 1).
    pub total_lines: usize,
    /// 1-based top line visible in the viewport.
    pub viewport_top: f64,
    /// Number of visible lines in the viewport.
    pub viewport_lines: f64,
    /// Optional 1-based cursor line.
    pub cursor_line: Option<usize>,
    pub palette: MinimapPalette,
}

/// Extract [`MinimapMark`]s for one side (or both sides) from `diffbandit-diff`
/// [`Hunk`]s.
pub fn marks_from_hunks(
    hunks: &[Hunk],
    side: MinimapSide,
    active_chunk: Option<usize>,
) -> Vec<MinimapMark> {
    let mut marks = Vec::with_capacity(hunks.len());
    for h in hunks {
        let active = active_chunk.is_some_and(|a| a > 0 && a == h.index);
        match side {
            MinimapSide::Left => {
                if matches!(h.kind, HunkKind::Delete | HunkKind::Change) && h.left.count > 0 {
                    marks.push(MinimapMark {
                        kind: h.kind,
                        start_line: h.left.start,
                        line_count: h.left.count,
                        active,
                    });
                }
            }
            MinimapSide::Right => {
                if matches!(h.kind, HunkKind::Add | HunkKind::Change) && h.right.count > 0 {
                    marks.push(MinimapMark {
                        kind: h.kind,
                        start_line: h.right.start,
                        line_count: h.right.count,
                        active,
                    });
                }
            }
            MinimapSide::Both => {
                let (start, count) = if h.right.count > 0 {
                    (h.right.start, h.right.count)
                } else {
                    (h.left.start, h.left.count)
                };
                marks.push(MinimapMark {
                    kind: h.kind,
                    start_line: start,
                    line_count: count,
                    active,
                });
            }
        }
    }
    marks
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn fill_rect(
    buf: &mut [u8],
    w: usize,
    h: usize,
    x0: usize,
    x1: usize,
    y0: f64,
    y1: f64,
    color: Rgb,
    alpha: f64,
) {
    if x0 >= x1 || y1 <= 0.0 || y0 >= h as f64 {
        return;
    }
    let py0 = (y0.floor() as isize).max(0) as usize;
    let py1 = ((y1.ceil() as isize) - 1).min(h as isize - 1);
    if py1 < py0 as isize {
        return;
    }
    let x1_clamped = x1.min(w);
    for py in py0..=(py1 as usize) {
        let cov = (y1.min((py + 1) as f64) - y0.max(py as f64)).clamp(0.0, 1.0);
        let a = cov * alpha;
        if a <= 0.0 {
            continue;
        }
        let row_off = py * w;
        for x in x0..x1_clamped {
            blend_over(buf, (row_off + x) * 4, color, a);
        }
    }
}

/// Convert a vertical pixel coordinate `py` inside a minimap of height
/// `height_px` back to a 1-based document line (for mouse click/drag navigation).
pub fn line_for_pixel_y(py: u32, height_px: u32, total_lines: usize) -> usize {
    let total = total_lines.max(1);
    let h = height_px.max(1) as f64;
    let frac = (py as f64 + 0.5) / h;
    ((frac * total as f64).floor() as usize + 1).clamp(1, total)
}

/// Rasterize a pixel-resolution overview minimap into a straight-alpha RGBA image.
pub fn render_minimap(marks: &[MinimapMark], spec: &MinimapSpec) -> RgbaImage {
    let w = spec.cols * spec.cell.w;
    let h = spec.rows * spec.cell.h;
    let mut img = RgbaImage::new_transparent(w, h);
    if w == 0 || h == 0 {
        return img;
    }

    let wu = w as usize;
    let hu = h as usize;
    let h_f = h as f64;
    let total = spec.total_lines.max(1) as f64;

    if let Some(bg) = spec.palette.track_bg {
        fill_rect(&mut img.pixels, wu, hu, 0, wu, 0.0, h_f, bg, 1.0);
    }

    // Translucent viewport thumb underneath marks so marks stay vivid and legible.
    let vp_top = ((spec.viewport_top - 1.0).max(0.0) / total) * h_f;
    let vp_bot = (((spec.viewport_top - 1.0 + spec.viewport_lines).min(total)) / total) * h_f;
    let vp_bot = vp_bot.max((vp_top + 4.0).min(h_f));
    fill_rect(
        &mut img.pixels,
        wu,
        hu,
        0,
        wu,
        vp_top,
        vp_bot,
        spec.palette.viewport_fill,
        0.13,
    );
    // Top & bottom 1px viewport thumb borders.
    fill_rect(
        &mut img.pixels,
        wu,
        hu,
        0,
        wu,
        vp_top,
        (vp_top + 1.0).min(h_f),
        spec.palette.viewport_border,
        0.55,
    );
    fill_rect(
        &mut img.pixels,
        wu,
        hu,
        0,
        wu,
        (vp_bot - 1.0).max(0.0),
        vp_bot,
        spec.palette.viewport_border,
        0.55,
    );

    // Inset horizontal band margins (1–2px on each side depending on pixel width).
    let pad = (wu / 6).clamp(1, 3);
    let band_x0 = pad;
    let band_x1 = wu.saturating_sub(pad).max(band_x0 + 1);
    let min_mark_px = (spec.cell.h as f64 / 12.0).max(2.0);

    // Paint inactive marks first, then active marks on top.
    for active_pass in [false, true] {
        for m in marks {
            if m.active != active_pass {
                continue;
            }
            let start0 = m.start_line.saturating_sub(1) as f64;
            let count = m.line_count.max(1) as f64;
            let mut y0 = (start0 / total) * h_f;
            let mut y1 = ((start0 + count) / total) * h_f;
            if y1 - y0 < min_mark_px {
                let mid = (y0 + y1) * 0.5;
                y0 = (mid - min_mark_px * 0.5).max(0.0);
                y1 = (y0 + min_mark_px).min(h_f);
            }
            let color = match m.kind {
                HunkKind::Add => spec.palette.add,
                HunkKind::Delete => spec.palette.delete,
                HunkKind::Change => spec.palette.change,
            };
            if m.active {
                // Full-width subtle halo + crisp semantic bar.
                fill_rect(
                    &mut img.pixels,
                    wu,
                    hu,
                    0,
                    wu,
                    (y0 - 1.0).max(0.0),
                    (y1 + 1.0).min(h_f),
                    spec.palette.active_border,
                    0.35,
                );
                fill_rect(&mut img.pixels, wu, hu, band_x0, band_x1, y0, y1, color, 1.0);
            } else {
                fill_rect(&mut img.pixels, wu, hu, band_x0, band_x1, y0, y1, color, 0.85);
            }
        }
    }

    // Crisp 2px cursor bar across the minimap.
    if let Some(cursor) = spec.cursor_line {
        let cy = ((cursor.saturating_sub(1) as f64 + 0.5) / total) * h_f;
        let half = (spec.cell.h as f64 / 24.0).max(1.0);
        fill_rect(
            &mut img.pixels,
            wu,
            hu,
            0,
            wu,
            (cy - half).max(0.0),
            (cy + half).min(h_f),
            spec.palette.cursor,
            0.95,
        );
    }

    img
}
