//! Pure ribbon geometry for the image (Kitty graphics) connector renderer.
//!
//! Models IntelliJ's diff divider (`DiffDividerDrawUtil.java` + `DiffDrawUtil.java`):
//! every chunk is a polygon between left screen rows `[lt, lb)` and right screen
//! rows `[rt, rb)` connected by two cubic bezier curves with control points at
//! 30% / 70% of the divider width (`CTRL_PROXIMITY_X = 0.3`).
//!
//! Mirrors `lua/diffbandit/connector/curves.lua` and `connector/width.lua`.

use std::fmt::Write;

use diffbandit_diff::{Hunk, HunkKind, MovedBlock};

use crate::color::Rgb;

/// `DiffDrawUtil.CTRL_PROXIMITY_X`: control points sit at 30% / 70% of divider width.
pub const CTRL_PROXIMITY_X: f64 = 0.3;

/// IntelliJ side-by-side divider width in line heights (`24px / 16.5px ≈ 1.45`).
pub const KITTY_DIVIDER_LINES: f64 = 1.45;

/// IntelliJ logical pixels per editor line (13pt font, default spacing).
pub const INTELLIJ_LINE_PX: f64 = 16.5;

/// Cell size in device pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellSize {
    pub w: u32,
    pub h: u32,
}

impl CellSize {
    #[inline]
    pub const fn new(w: u32, h: u32) -> Self {
        Self { w, h }
    }

    /// HiDPI fallback estimate when the tty cannot report pixel dimensions.
    pub const HIDPI_ESTIMATE: Self = Self { w: 20, h: 40 };
}

/// Curve width in device pixels for a cell size and divider-width multiplier
/// (default [`KITTY_DIVIDER_LINES`]).
pub fn kitty_divider_px(divider_lines: f64, cell: CellSize) -> f64 {
    (cell.w as f64).max(divider_lines * cell.h as f64)
}

/// Minimum connector core width (in cells) that, together with two separator
/// columns, holds the curve.
pub fn kitty_core_cols(divider_lines: f64, cell: CellSize) -> usize {
    let px = kitty_divider_px(divider_lines, cell);
    let total_cells = ((px / cell.w as f64) - 1e-9).ceil() as isize;
    (total_cells - 2).max(1) as usize
}

/// Viewport projection parameters for [`ribbons_from_hunks`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    /// 1-based fractional top line visible in the left pane.
    pub left_topline: f64,
    /// 1-based fractional top line visible in the right pane.
    pub right_topline: f64,
    /// Height of the visible viewport in screen rows.
    pub rows: usize,
    /// 1-based index of the active hunk/chunk (drawn last with emphasis borders).
    pub active_chunk: Option<usize>,
    /// Mirror screen sides (used by merge Remote->Result right-side divider).
    pub mirror: bool,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            left_topline: 1.0,
            right_topline: 1.0,
            rows: 0,
            active_chunk: None,
            mirror: false,
        }
    }
}

/// Default opacity for inactive moved-block cross-ribbons (subtle background flow).
pub const INACTIVE_MOVE_ALPHA: f32 = 0.24;

/// One ribbon ready to rasterize, in 0-based fractional screen-row coordinates.
///
/// Offscreen extents intentionally keep their unclamped negative / beyond-height
/// values so curves maintain true slope; the rasterizer clips pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ribbon {
    pub kind: HunkKind,
    pub chunk: usize,
    pub active: bool,
    pub lt: f64,
    pub lb: f64,
    pub rt: f64,
    pub rb: f64,
    /// True when this ribbon links a moved block's source and destination.
    pub is_move: bool,
    /// Opacity multiplier in `(0.0, 1.0]` (`1.0` = fully opaque).
    pub alpha: f32,
    /// Optional explicit fill color override (used by FFI/theme integrations).
    pub custom_fill: Option<Rgb>,
}

#[inline]
fn kind_rank(kind: HunkKind) -> u8 {
    match kind {
        HunkKind::Change => 1,
        HunkKind::Delete => 2,
        HunkKind::Add => 3,
    }
}

/// Insertion boundary under an origin row (`0` = top of file).
#[inline]
fn boundary_row(origin: usize, topline: f64) -> f64 {
    (origin + 1) as f64 - topline
}

/// Build viewport-culled, paint-ordered [`Ribbon`]s directly from
/// `diffbandit-diff` [`Hunk`]s.
///
/// Paint order matches `curves.lua`: inactive chunks first (sorted by chunk
/// index, then `change < delete < add`), active chunk last so its border sits
/// on top.
pub fn ribbons_from_hunks(hunks: &[Hunk], view: Viewport) -> Vec<Ribbon> {
    ribbons_from_hunks_and_moves(hunks, &[], view, None)
}

/// Build viewport-culled, paint-ordered [`Ribbon`]s from both `hunks` and
/// detected [`MovedBlock`]s.
///
/// Deleted/added hunks wholly covered by a moved block yield their gutter slot
/// to the cross-linking violet moved ribbon (subtle translucent when inactive,
/// bold opaque with active border when focused).
pub fn ribbons_from_hunks_and_moves(
    hunks: &[Hunk],
    moves: &[MovedBlock],
    view: Viewport,
    active_move_id: Option<usize>,
) -> Vec<Ribbon> {
    let rows_f = view.rows as f64;
    let mut out = Vec::with_capacity(hunks.len() + moves.len());

    let mut push = |kind: HunkKind,
                    chunk: usize,
                    l_top: f64,
                    l_bot: f64,
                    r_top: f64,
                    r_bot: f64,
                    is_move: bool,
                    active_override: Option<bool>,
                    alpha: f32| {
        if l_bot <= 0.0 && r_bot <= 0.0 {
            return;
        }
        if l_top >= rows_f && r_top >= rows_f {
            return;
        }
        let active = active_override.unwrap_or_else(|| view.active_chunk.is_some_and(|a| a > 0 && a == chunk));
        let (lt, lb, rt, rb) = if view.mirror {
            (r_top, r_bot, l_top, l_bot)
        } else {
            (l_top, l_bot, r_top, r_bot)
        };
        out.push(Ribbon {
            kind,
            chunk,
            active,
            lt,
            lb,
            rt,
            rb,
            is_move,
            alpha,
            custom_fill: None,
        });
    };

    let fully_moved_hunk = |h: &Hunk| -> bool {
        if moves.is_empty() {
            return false;
        }
        match h.kind {
            HunkKind::Delete => moves.iter().any(|m| {
                m.left_hunk == h.index
                    && m.left.start == h.left.start
                    && m.left.count == h.left.count
            }),
            HunkKind::Add => moves.iter().any(|m| {
                m.right_hunk == h.index
                    && m.right.start == h.right.start
                    && m.right.count == h.right.count
            }),
            HunkKind::Change => false,
        }
    };

    for h in hunks {
        if fully_moved_hunk(h) {
            continue;
        }
        match h.kind {
            HunkKind::Change => {
                if h.left.count > 0 && h.right.count > 0 {
                    let l_top = h.left.start as f64 - view.left_topline;
                    let l_bot = (h.left.start + h.left.count) as f64 - view.left_topline;
                    let r_top = h.right.start as f64 - view.right_topline;
                    let r_bot = (h.right.start + h.right.count) as f64 - view.right_topline;
                    push(HunkKind::Change, h.index, l_top, l_bot, r_top, r_bot, false, None, 1.0);
                }
            }
            HunkKind::Add => {
                if h.right.count > 0 {
                    let y = boundary_row(h.left.start, view.left_topline);
                    let r_top = h.right.start as f64 - view.right_topline;
                    let r_bot = (h.right.start + h.right.count) as f64 - view.right_topline;
                    push(HunkKind::Add, h.index, y, y, r_top, r_bot, false, None, 1.0);
                }
            }
            HunkKind::Delete => {
                if h.left.count > 0 {
                    let l_top = h.left.start as f64 - view.left_topline;
                    let l_bot = (h.left.start + h.left.count) as f64 - view.left_topline;
                    let y = boundary_row(h.right.start, view.right_topline);
                    push(HunkKind::Delete, h.index, l_top, l_bot, y, y, false, None, 1.0);
                }
            }
        }
    }

    for m in moves {
        let l_top = m.left.start as f64 - view.left_topline;
        let l_bot = (m.left.start + m.left.count) as f64 - view.left_topline;
        let r_top = m.right.start as f64 - view.right_topline;
        let r_bot = (m.right.start + m.right.count) as f64 - view.right_topline;
        let left_vis = l_bot > 0.0 && l_top < rows_f;
        let right_vis = r_bot > 0.0 && r_top < rows_f;
        let is_active = active_move_id == Some(m.id)
            || view
                .active_chunk
                .is_some_and(|a| a > 0 && (a == m.left_hunk || a == m.right_hunk));
        // Only draw subtle inactive cross-ribbon when both ends are visible
        // (avoids spaghetti diagonal streaks offscreen); when active, always
        // draw the trajectory so the user sees which direction the peer lives.
        if is_active || (left_vis && right_vis) {
            let alpha = if is_active { 1.0 } else { INACTIVE_MOVE_ALPHA };
            push(
                HunkKind::Change,
                m.id,
                l_top,
                l_bot,
                r_top,
                r_bot,
                true,
                Some(is_active),
                alpha,
            );
        }
    }

    sort_ribbons(&mut out);
    out
}

/// Sort ribbons into canonical paint order:
/// inactive moved (translucent background) -> inactive normal -> active normal -> active moved.
pub fn sort_ribbons(ribbons: &mut [Ribbon]) {
    ribbons.sort_by(|a, b| {
        let layer = |r: &Ribbon| -> u8 {
            match (r.active, r.is_move) {
                (false, true) => 0,
                (false, false) => 1,
                (true, false) => 2,
                (true, true) => 3,
            }
        };
        layer(a)
            .cmp(&layer(b))
            .then_with(|| a.chunk.cmp(&b.chunk))
            .then_with(|| kind_rank(a.kind).cmp(&kind_rank(b.kind)))
    });
}

/// Stable deduplication key quantized to device pixels (`cell_h`), matching
/// `curves.lua:geometry_key`.
pub fn geometry_key(ribbons: &[Ribbon], cell_h: u32) -> String {
    let q = cell_h.max(1) as f64;
    let mut out = String::with_capacity(ribbons.len() * 24);
    for (i, r) in ribbons.iter().enumerate() {
        if i > 0 {
            out.push(';');
        }
        let k = if r.is_move {
            'm'
        } else {
            match r.kind {
                HunkKind::Add => 'a',
                HunkKind::Delete => 'd',
                HunkKind::Change => 'c',
            }
        };
        let a_tag = if r.alpha < 0.99 {
            (r.alpha * 100.0).round() as u32
        } else {
            100
        };
        let _ = write!(
            out,
            "{}{}:{},{},{},{}{}{}",
            k,
            r.chunk,
            (r.lt * q + 0.5).floor() as i64,
            (r.lb * q + 0.5).floor() as i64,
            (r.rt * q + 0.5).floor() as i64,
            (r.rb * q + 0.5).floor() as i64,
            if r.active { "*" } else { "" },
            if a_tag < 100 { format!("@{a_tag}") } else { String::new() },
        );
    }
    out
}
