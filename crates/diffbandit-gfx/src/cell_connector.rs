//! Pure-Rust, zero-dependency port of `diffbandit.nvim`'s cell (Unicode glyph)
//! connector router, viewport projector, collision solver, and width pressure
//! sizer (`lua/diffbandit/connector/init.lua` + `width.lua`).
//!
//! Renders non-Kitty diff connectors using native terminal underlines (`SGR 4`),
//! vertical rails (`│`), solid change corridors, and directional corner wedges
//! (`◥`, `◤`, `◢`, `◣`, or optional Powerline cell-fill wedges ``, ``, ``, ``).
//!
//! Physical cell-edge model (why every ±1 below exists):
//! - Native terminal underlines sit on the BOTTOM edge of a cell.
//! - Vertical rails (`│`) span from the TOP edge to the BOTTOM edge of a cell.
//! - Top-docked wedges (`◥`, `◤`) meet an underline on `row - 1` along their TOP edge.
//! - Bottom-docked wedges (`◢`, `◣`) meet an underline on `row` along their BOTTOM edge.

use std::collections::HashMap;

use diffbandit_diff::{Hunk, HunkKind};

/// Canonical eight-rail visibility cap matching `connector/width.lua`.
pub const MAX_VISIBLE_CONNECTOR_ROUTES: usize = 8;

/// Default minimum connector core width (excluding the two wedge columns).
pub const MIN_CONNECTOR_CORE_WIDTH: usize = 3;

/// Default maximum connector core width for 2-way diffs.
pub const DEFAULT_MAX_CONNECTOR_CORE_WIDTH: usize = 20;

/// Maximum backtrack steps for the primary core-width solve.
const LIVE_BACKTRACK_LIMIT: usize = 500;

/// Maximum backtrack steps for width-search retries.
const WIDTH_SEARCH_BACKTRACK_LIMIT: usize = 20_000;

/// Side of the diff connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
}

/// Horizontal segment docking side inside the connector core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SegmentSide {
    Left,
    Right,
    Both,
}

/// Wedge glyph family for cell-mode connectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WedgeStyle {
    /// Standard Unicode geometric triangles (`◥ ◤ ◢ ◣`, U+25E2–25E5).
    #[default]
    Unicode,
    /// Powerline extra diagonal triangles (`   `, U+E0B8/BA/BC/BE) for
    /// terminals/fonts where geometric triangles leave a sub-pixel gap.
    CellFill,
}

/// Document-space connector path derived from a diff [`Hunk`].
#[derive(Debug, Clone)]
pub struct BasePath {
    pub kind: HunkKind,
    pub chunk: usize,
    pub origin_side: Side,
    pub target_side: Side,
    pub origin_display_row: isize,
    pub triangle_display_row: isize,
    pub target_start_index: Option<usize>,
    pub target_end_index: Option<usize>,
    pub origin_left_index: Option<usize>,
    pub origin_right_index: Option<usize>,
    pub start_left_index: Option<usize>,
    pub end_left_index: Option<usize>,
    pub start_right_index: Option<usize>,
    pub end_right_index: Option<usize>,
    pub offset: bool,
    pub synthetic_origin: bool,
}

#[derive(Debug, Clone)]
struct ChangeLink {
    from_side: Side,
    from_row: isize,
    from_glyph: char,
    from_visible: bool,
    to_side: Side,
    to_row: isize,
    to_glyph: char,
    to_visible: bool,
    no_vertical: bool,
    underline_row: Option<isize>,
    overflow_hidden: bool,
}

#[derive(Debug, Clone, Copy)]
struct ChangeEdge {
    side: Side,
    row: isize,
    glyph: char,
}

#[derive(Debug, Clone)]
struct ProjectedPath {
    kind: HunkKind,
    chunk: usize,
    group_id: usize,
    origin_side: Side,
    target_side: Side,
    origin_display_row: isize,
    triangle_display_row: isize,
    synthetic_origin: bool,
    triangle_glyph: char,
    connect_tail_on_triangle_row: bool,
    hide_triangle: bool,
    suppress_tail: bool,
    viewport_solid_start: Option<isize>,
    viewport_solid_end: Option<isize>,
    viewport_change_links: Vec<ChangeLink>,
    viewport_change_edges: Vec<ChangeEdge>,
    overflow_hidden: bool,
}

#[derive(Debug, Clone)]
enum RouteSegment {
    Horizontal {
        row: isize,
        start_col: usize,
        end_col: usize,
        side: SegmentSide,
    },
    Vertical {
        start_row: isize,
        end_row: isize,
        col: usize,
    },
}

#[derive(Debug, Clone)]
struct Route {
    kind: HunkKind,
    path_idx: usize,
    link_idx: Option<usize>,
    chunk: usize,
    group_id: usize,
    order: usize,
    source_side: Side,
    source_row: isize,
    source_visible: bool,
    target_side: Side,
    target_row: isize,
    target_visible: bool,
    suppress_source: bool,
    suppress_target: bool,
    include_source_pipe: bool,
    include_target_pipe: bool,
    avoid_change_inner_rail: bool,
    no_vertical: bool,
    shared_visible_endpoint: bool,
    direction: i8,
    vertical_span: Option<(isize, isize)>,
    rail_col: Option<usize>,
    segments: Vec<RouteSegment>,
}

#[derive(Debug, Clone)]
struct RoutePlan {
    routes: Vec<Route>,
    hidden: Vec<(usize, Option<usize>)>,
    success: bool,
}

/// Parameters controlling one cell-connector frame render.
#[derive(Debug, Clone, Copy)]
pub struct CellConnectorSpec {
    /// 1-based top visible line of the left pane.
    pub left_topline: usize,
    /// 1-based top visible line of the right pane.
    pub right_topline: usize,
    /// Viewport height in screen rows.
    pub rows: usize,
    /// Width of the inner connector core (excluding the 2 outer wedge columns).
    /// Total rendered gutter width is `core_width + 2`.
    pub core_width: usize,
    /// 1-based index of the currently active/focused hunk, if any.
    pub active_chunk: Option<usize>,
    /// Mirror columns and wedges horizontally (for inverted pair renderers).
    pub mirror_sides: bool,
    /// Swap `Add <-> Delete` semantic colors (used on `RESULT -> REMOTE` merge gutter).
    pub mirror_colors: bool,
    /// Wedge glyph family (standard Unicode or Powerline cell-fill).
    pub wedge_style: WedgeStyle,
    /// Maximum concurrent vertical rails per row (default 8).
    pub max_visible_routes: usize,
}

impl CellConnectorSpec {
    pub const fn new(left_topline: usize, right_topline: usize, rows: usize, core_width: usize) -> Self {
        Self {
            left_topline,
            right_topline,
            rows,
            core_width,
            active_chunk: None,
            mirror_sides: false,
            mirror_colors: false,
            wedge_style: WedgeStyle::Unicode,
            max_visible_routes: MAX_VISIBLE_CONNECTOR_ROUTES,
        }
    }
}

/// Single rendered cell inside the connector gutter (`left_wedge | core | right_wedge`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectorCell {
    pub glyph: char,
    pub fg_kind: Option<HunkKind>,
    pub bg_kind: Option<HunkKind>,
    pub ul_kind: Option<HunkKind>,
    pub active: bool,
    pub bold: bool,
}

impl Default for ConnectorCell {
    fn default() -> Self {
        Self {
            glyph: ' ',
            fg_kind: None,
            bg_kind: None,
            ul_kind: None,
            active: false,
            bold: false,
        }
    }
}

/// Complete cell-grid output for a connector gutter (`rows` × `total_width`).
#[derive(Debug, Clone)]
pub struct CellConnectorFrame {
    pub rows: usize,
    pub core_width: usize,
    pub total_width: usize,
    /// Row-major `rows * total_width` grid; col `0` = left wedge,
    /// `1..=core_width` = core, `core_width + 1` = right wedge.
    pub cells: Vec<ConnectorCell>,
    /// Whether the route solver placed every non-overflow route without hiding.
    pub solved_cleanly: bool,
}

impl CellConnectorFrame {
    #[inline]
    pub fn cell(&self, row: usize, col: usize) -> Option<&ConnectorCell> {
        if row < self.rows && col < self.total_width {
            self.cells.get(row * self.total_width + col)
        } else {
            None
        }
    }

    #[inline]
    fn cell_mut(&mut self, row: usize, col: usize) -> Option<&mut ConnectorCell> {
        if row < self.rows && col < self.total_width {
            self.cells.get_mut(row * self.total_width + col)
        } else {
            None
        }
    }
}

#[inline]
fn triangle_glyph(side: Side, from_below: bool) -> char {
    match (side, from_below) {
        (Side::Right, false) => '◥',
        (Side::Right, true) => '◢',
        (Side::Left, false) => '◤',
        (Side::Left, true) => '◣',
    }
}

#[inline]
fn map_display_glyph(mut glyph: char, mirror: bool, style: WedgeStyle) -> char {
    if mirror {
        glyph = match glyph {
            '◤' => '◥',
            '◥' => '◤',
            '◢' => '◣',
            '◣' => '◢',
            other => other,
        };
    }
    if style == WedgeStyle::CellFill {
        glyph = match glyph {
            '◢' => '\u{E0BA}',
            '◣' => '\u{E0B8}',
            '◤' => '\u{E0BC}',
            '◥' => '\u{E0BE}',
            other => other,
        };
    }
    glyph
}

#[inline]
fn map_color_kind(kind: HunkKind, mirror_colors: bool) -> HunkKind {
    if !mirror_colors {
        return kind;
    }
    match kind {
        HunkKind::Add => HunkKind::Delete,
        HunkKind::Delete => HunkKind::Add,
        HunkKind::Change => HunkKind::Change,
    }
}

#[inline]
fn rail_span(
    source_row: isize,
    target_row: isize,
    include_source_pipe: bool,
    include_target_pipe: bool,
) -> (isize, isize) {
    let mut start_row = source_row.min(target_row) + 1;
    let mut end_row = source_row.max(target_row) - 1;
    if include_source_pipe {
        if source_row < target_row {
            start_row = source_row;
        } else {
            end_row = source_row;
        }
    }
    if include_target_pipe {
        if target_row < source_row {
            start_row = target_row;
        } else {
            end_row = target_row;
        }
    }
    (start_row, end_row)
}

#[inline]
fn endpoint_underline_row(side: Side, row: isize, glyph: char, viewport_topline: isize) -> isize {
    if (side == Side::Left && glyph == '◤') || (side == Side::Right && glyph == '◥') {
        (row - 1).max(viewport_topline)
    } else {
        row
    }
}

/// Build document-stable connector base paths directly from diff [`Hunk`]s.
pub fn build_base_paths(hunks: &[Hunk]) -> Vec<BasePath> {
    let mut paths = Vec::with_capacity(hunks.len());
    for h in hunks {
        match h.kind {
            HunkKind::Add => {
                if h.right.count == 0 {
                    continue;
                }
                let target_start = h.right.start;
                let target_end = h.right.start + h.right.count - 1;
                let (origin_left, origin_display, synthetic_origin) = if h.left.start > 0 {
                    (Some(h.left.start), h.left.start as isize, false)
                } else {
                    (None, target_start as isize, true)
                };
                paths.push(BasePath {
                    kind: HunkKind::Add,
                    chunk: h.index,
                    origin_side: Side::Left,
                    target_side: Side::Right,
                    origin_display_row: origin_display,
                    triangle_display_row: target_start as isize,
                    target_start_index: Some(target_start),
                    target_end_index: Some(target_end),
                    origin_left_index: origin_left,
                    origin_right_index: None,
                    start_left_index: None,
                    end_left_index: None,
                    start_right_index: None,
                    end_right_index: None,
                    offset: false,
                    synthetic_origin,
                });
            }
            HunkKind::Delete => {
                if h.left.count == 0 {
                    continue;
                }
                let target_start = h.left.start;
                let target_end = h.left.start + h.left.count - 1;
                let (origin_right, origin_display, synthetic_origin) = if h.right.start > 0 {
                    (Some(h.right.start), h.right.start as isize, false)
                } else {
                    (None, target_start as isize, true)
                };
                paths.push(BasePath {
                    kind: HunkKind::Delete,
                    chunk: h.index,
                    origin_side: Side::Right,
                    target_side: Side::Left,
                    origin_display_row: origin_display,
                    triangle_display_row: target_start as isize,
                    target_start_index: Some(target_start),
                    target_end_index: Some(target_end),
                    origin_left_index: None,
                    origin_right_index: origin_right,
                    start_left_index: None,
                    end_left_index: None,
                    start_right_index: None,
                    end_right_index: None,
                    offset: false,
                    synthetic_origin,
                });
            }
            HunkKind::Change => {
                if h.left.count == 0 || h.right.count == 0 {
                    continue;
                }
                let ls = h.left.start;
                let le = h.left.start + h.left.count - 1;
                let rs = h.right.start;
                let re = h.right.start + h.right.count - 1;
                let offset = ls != rs || h.left.count != h.right.count;
                paths.push(BasePath {
                    kind: HunkKind::Change,
                    chunk: h.index,
                    origin_side: Side::Left,
                    target_side: Side::Right,
                    origin_display_row: ls as isize,
                    triangle_display_row: ls as isize,
                    target_start_index: None,
                    target_end_index: None,
                    origin_left_index: None,
                    origin_right_index: None,
                    start_left_index: Some(ls),
                    end_left_index: Some(le),
                    start_right_index: Some(rs),
                    end_right_index: Some(re),
                    offset,
                    synthetic_origin: false,
                });
            }
        }
    }
    paths
}

/// Pressure sizer matching `connector/width.lua::pressure_core_width`.
///
/// Computed once per document (never mid-scroll) so gutter width stays stable
/// while providing enough columns for simultaneous overlapping rails.
pub fn pressure_core_width(
    paths: &[BasePath],
    minimum_width: usize,
    maximum_width: usize,
    viewport_rows: Option<usize>,
) -> usize {
    let min_w = minimum_width.max(MIN_CONNECTOR_CORE_WIDTH);
    let max_w = maximum_width.max(min_w);

    let mut doc_events: HashMap<isize, isize> = HashMap::new();
    let mut left_events: HashMap<isize, isize> = HashMap::new();
    let mut right_events: HashMap<isize, isize> = HashMap::new();
    let scroll_reach = viewport_rows.map(|r| r.saturating_sub(1) as isize);

    let add_range = |events: &mut HashMap<isize, isize>, a: isize, b: isize, reach: isize| {
        let (s, e) = if a <= b { (a, b) } else { (b, a) };
        *events.entry(s - reach).or_insert(0) += 1;
        *events.entry(e + 1).or_insert(0) -= 1;
    };

    for p in paths {
        match p.kind {
            HunkKind::Add | HunkKind::Delete => {
                add_range(
                    &mut doc_events,
                    p.origin_display_row,
                    p.triangle_display_row,
                    0,
                );
                if let Some(reach) = scroll_reach {
                    if p.kind == HunkKind::Add {
                        if let Some(o) = p.origin_left_index {
                            add_range(&mut left_events, o as isize, o as isize, reach);
                        }
                        if let (Some(ts), Some(te)) = (p.target_start_index, p.target_end_index) {
                            add_range(&mut right_events, ts as isize, te as isize, reach);
                        }
                    } else {
                        if let (Some(ts), Some(te)) = (p.target_start_index, p.target_end_index) {
                            add_range(&mut left_events, ts as isize, te as isize, reach);
                        }
                        if let Some(o) = p.origin_right_index {
                            add_range(&mut right_events, o as isize, o as isize, reach);
                        }
                    }
                }
            }
            HunkKind::Change => {
                if let (Some(ls), Some(le), Some(rs), Some(re)) = (
                    p.start_left_index,
                    p.end_left_index,
                    p.start_right_index,
                    p.end_right_index,
                ) {
                    if p.offset {
                        add_range(
                            &mut doc_events,
                            ls.min(rs) as isize,
                            le.max(re) as isize,
                            0,
                        );
                    }
                    if let Some(reach) = scroll_reach {
                        add_range(&mut left_events, ls as isize, le as isize, reach);
                        add_range(&mut right_events, rs as isize, re as isize, reach);
                    }
                }
            }
        }
    }

    fn max_overlap(events: &HashMap<isize, isize>) -> usize {
        let mut pairs: Vec<(isize, isize)> = events.iter().map(|(&k, &v)| (k, v)).collect();
        pairs.sort_unstable_by_key(|&(k, _)| k);
        let mut active: isize = 0;
        let mut peak: isize = 0;
        for (_, delta) in pairs {
            active += delta;
            if active > peak {
                peak = active;
            }
        }
        peak.max(0) as usize
    }

    let mut doc_pressure = max_overlap(&doc_events);
    if doc_pressure > 0 {
        doc_pressure += 1;
    }
    let scroll_pressure = max_overlap(&left_events)
        .max(max_overlap(&right_events))
        .min(MAX_VISIBLE_CONNECTOR_ROUTES);
    let max_pressure = doc_pressure.max(scroll_pressure);
    let required = min_w.saturating_add(max_pressure * 2);
    required.clamp(min_w, max_w)
}

/// Convenience helper: compute cell-mode core width directly from diff hunks.
pub fn pressure_core_width_for_hunks(
    hunks: &[Hunk],
    minimum_width: usize,
    maximum_width: usize,
    viewport_rows: Option<usize>,
) -> usize {
    let paths = build_base_paths(hunks);
    pressure_core_width(&paths, minimum_width, maximum_width, viewport_rows)
}

fn project_for_toplines(
    paths: &[BasePath],
    left_topline: usize,
    right_topline: usize,
    left_height: usize,
    right_height: usize,
) -> Vec<ProjectedPath> {
    let lt = left_topline.max(1) as isize;
    let rt = right_topline.max(1) as isize;
    let lh = left_height.max(1) as isize;
    let rh = right_height.max(1) as isize;
    let right_to_conn = |right_index: isize| -> isize { lt + (right_index - rt) };

    let mut projected = Vec::new();

    for (group_id, p) in paths.iter().enumerate() {
        match p.kind {
            HunkKind::Add => {
                let Some(block_start) = p.target_start_index.map(|v| v as isize) else {
                    continue;
                };
                let Some(block_end) = p.target_end_index.map(|v| v as isize) else {
                    continue;
                };
                let origin_row = p
                    .origin_left_index
                    .map(|v| v as isize)
                    .unwrap_or(p.origin_display_row);
                let clip_lo = rt;
                let clip_hi = rt + rh - 1;
                let origin_visible = origin_row >= lt && origin_row < lt + lh;

                let mut emit = |target_index: isize, glyph: char, show_tri: bool, suppress_tail: bool| {
                    let target_row = right_to_conn(target_index);
                    let from_below = glyph == triangle_glyph(Side::Right, true);
                    projected.push(ProjectedPath {
                        kind: HunkKind::Add,
                        chunk: p.chunk,
                        group_id,
                        origin_side: Side::Left,
                        target_side: Side::Right,
                        origin_display_row: origin_row,
                        triangle_display_row: target_row,
                        synthetic_origin: p.synthetic_origin,
                        triangle_glyph: glyph,
                        connect_tail_on_triangle_row: from_below && show_tri,
                        hide_triangle: !show_tri,
                        suppress_tail,
                        viewport_solid_start: None,
                        viewport_solid_end: None,
                        viewport_change_links: Vec::new(),
                        viewport_change_edges: Vec::new(),
                        overflow_hidden: false,
                    });
                };

                let vis_start = block_start.max(clip_lo);
                let vis_end = block_end.min(clip_hi);
                if vis_start > vis_end {
                    if origin_visible && !p.synthetic_origin {
                        if block_start > clip_hi {
                            emit(clip_hi + 1, triangle_glyph(Side::Right, false), false, true);
                        } else if block_end < clip_lo {
                            emit(clip_lo - 1, triangle_glyph(Side::Right, true), false, true);
                        }
                    }
                    continue;
                }

                let vis_start_row = right_to_conn(vis_start);
                let vis_end_row = right_to_conn(vis_end);

                if !origin_visible {
                    let target = if vis_end_row < origin_row {
                        vis_end
                    } else if vis_start_row > origin_row {
                        vis_start
                    } else {
                        block_start
                    };
                    // Real-edge-only docking: no synthetic triangles at viewport clip edges.
                    let show_tri = (target == block_start && block_start >= clip_lo)
                        || (target == block_end && block_end <= clip_hi);
                    let glyph = if vis_start_row < origin_row { '◢' } else { '◥' };
                    emit(target, glyph, show_tri, false);
                } else if vis_start_row > origin_row {
                    emit(vis_start, triangle_glyph(Side::Right, false), true, false);
                } else if vis_end_row < origin_row {
                    emit(vis_end, triangle_glyph(Side::Right, true), true, false);
                } else {
                    let origin_target = rt + (origin_row - lt);
                    let (target_above, target_below) = if vis_start_row == origin_row {
                        (vis_start, vis_start + 1)
                    } else {
                        (origin_target, origin_target + 1)
                    };
                    if target_above >= vis_start && target_above <= vis_end {
                        emit(target_above, triangle_glyph(Side::Right, true), true, false);
                    }
                    if target_below >= vis_start && target_below <= vis_end {
                        emit(target_below, triangle_glyph(Side::Right, false), true, false);
                    }
                }
            }
            HunkKind::Delete => {
                let Some(block_start) = p.target_start_index.map(|v| v as isize) else {
                    continue;
                };
                let Some(block_end) = p.target_end_index.map(|v| v as isize) else {
                    continue;
                };
                let origin_row = p
                    .origin_right_index
                    .map(|v| right_to_conn(v as isize))
                    .unwrap_or(p.origin_display_row);
                let clip_lo = lt;
                let clip_hi = lt + lh - 1;
                let origin_visible = origin_row >= lt && origin_row < lt + lh;

                let mut emit = |target_index: isize, glyph: char, show_tri: bool, suppress_tail: bool| {
                    let target_row = target_index;
                    let from_below = glyph == triangle_glyph(Side::Left, true);
                    projected.push(ProjectedPath {
                        kind: HunkKind::Delete,
                        chunk: p.chunk,
                        group_id,
                        origin_side: Side::Right,
                        target_side: Side::Left,
                        origin_display_row: origin_row,
                        triangle_display_row: target_row,
                        synthetic_origin: p.synthetic_origin,
                        triangle_glyph: glyph,
                        connect_tail_on_triangle_row: from_below && show_tri,
                        hide_triangle: !show_tri,
                        suppress_tail,
                        viewport_solid_start: None,
                        viewport_solid_end: None,
                        viewport_change_links: Vec::new(),
                        viewport_change_edges: Vec::new(),
                        overflow_hidden: false,
                    });
                };

                let vis_start = block_start.max(clip_lo);
                let vis_end = block_end.min(clip_hi);
                if vis_start > vis_end {
                    if origin_visible && !p.synthetic_origin {
                        if block_start > clip_hi {
                            emit(clip_hi + 1, triangle_glyph(Side::Left, false), false, true);
                        } else if block_end < clip_lo {
                            emit(clip_lo - 1, triangle_glyph(Side::Left, true), false, true);
                        }
                    }
                    continue;
                }

                let vis_start_row = vis_start;
                let vis_end_row = vis_end;

                if !origin_visible {
                    let target = if vis_end_row < origin_row {
                        vis_end
                    } else if vis_start_row > origin_row {
                        vis_start
                    } else {
                        block_start
                    };
                    let show_tri = (target == block_start && block_start >= clip_lo)
                        || (target == block_end && block_end <= clip_hi);
                    let glyph = triangle_glyph(Side::Left, origin_row > target);
                    emit(target, glyph, show_tri, false);
                } else if vis_start_row > origin_row {
                    emit(vis_start, triangle_glyph(Side::Left, false), true, false);
                } else if vis_end_row < origin_row {
                    emit(vis_end, triangle_glyph(Side::Left, true), true, false);
                } else {
                    let (target_above, target_below) = if vis_start_row == origin_row {
                        (vis_start, vis_start + 1)
                    } else {
                        (origin_row, origin_row + 1)
                    };
                    if target_above >= vis_start && target_above <= vis_end {
                        emit(target_above, triangle_glyph(Side::Left, true), true, false);
                    }
                    if target_below >= vis_start && target_below <= vis_end {
                        emit(target_below, triangle_glyph(Side::Left, false), true, false);
                    }
                }
            }
            HunkKind::Change => {
                let (Some(sl), Some(el), Some(sr), Some(er)) = (
                    p.start_left_index.map(|v| v as isize),
                    p.end_left_index.map(|v| v as isize),
                    p.start_right_index.map(|v| v as isize),
                    p.end_right_index.map(|v| v as isize),
                ) else {
                    continue;
                };

                let lvs = sl.max(lt);
                let lve = el.min(lt + lh - 1);
                let rvis = sr.max(rt);
                let rvie = er.min(rt + rh - 1);

                let left_vis = (lvs <= lve).then_some((lvs, lve));
                let right_vis = (rvis <= rvie).then_some((
                    right_to_conn(rvis),
                    right_to_conn(rvie),
                    rvis,
                    rvie,
                ));

                let mut solid = None;
                let mut links = Vec::new();
                let mut edges = Vec::new();

                let push_link = |links: &mut Vec<ChangeLink>,
                                 from_side: Side,
                                 from_row: isize,
                                 to_side: Side,
                                 to_row: isize,
                                 show_from: bool,
                                 show_to: bool,
                                 no_vertical: bool,
                                 underline_row: Option<isize>| {
                    links.push(ChangeLink {
                        from_side,
                        from_row,
                        from_glyph: triangle_glyph(from_side, to_row > from_row),
                        from_visible: show_from,
                        to_side,
                        to_row,
                        to_glyph: triangle_glyph(to_side, from_row > to_row),
                        to_visible: show_to,
                        no_vertical,
                        underline_row,
                        overflow_hidden: false,
                    });
                };

                match (left_vis, right_vis) {
                    (Some((ls, le)), Some((rs, re, _, _))) => {
                        let overlap_start = ls.max(rs);
                        let overlap_end = le.min(re);
                        if overlap_start <= overlap_end {
                            solid = Some((overlap_start, overlap_end));
                            if rs < overlap_start {
                                let edge_row = overlap_start - 1;
                                edges.push(ChangeEdge {
                                    side: Side::Right,
                                    row: edge_row,
                                    glyph: triangle_glyph(Side::Right, overlap_start > edge_row),
                                });
                            }
                            if ls < overlap_start {
                                let edge_row = overlap_start - 1;
                                edges.push(ChangeEdge {
                                    side: Side::Left,
                                    row: edge_row,
                                    glyph: triangle_glyph(Side::Left, overlap_start > edge_row),
                                });
                            }
                            if re > overlap_end {
                                let edge_row = overlap_end + 1;
                                edges.push(ChangeEdge {
                                    side: Side::Right,
                                    row: edge_row,
                                    glyph: triangle_glyph(Side::Right, overlap_end > edge_row),
                                });
                            }
                            if le > overlap_end {
                                let edge_row = overlap_end + 1;
                                edges.push(ChangeEdge {
                                    side: Side::Left,
                                    row: edge_row,
                                    glyph: triangle_glyph(Side::Left, overlap_end > edge_row),
                                });
                            }
                        } else if re < ls {
                            if re + 1 == ls {
                                push_link(&mut links, Side::Right, re, Side::Left, ls, true, true, true, Some(re));
                            } else {
                                push_link(&mut links, Side::Right, re, Side::Left, ls, true, true, false, None);
                            }
                        } else if le < rs {
                            if le + 1 == rs {
                                push_link(&mut links, Side::Left, le, Side::Right, rs, true, true, true, Some(le));
                            } else {
                                push_link(&mut links, Side::Left, le, Side::Right, rs, true, true, false, None);
                            }
                        }
                    }
                    (Some((ls, le)), None) => {
                        let proj_rs = right_to_conn(sr);
                        let proj_re = right_to_conn(er);
                        if proj_re < ls {
                            push_link(
                                &mut links,
                                Side::Left,
                                ls,
                                Side::Right,
                                lt - 1,
                                ls == sl,
                                false,
                                false,
                                Some((ls - 1).max(lt)),
                            );
                        } else if proj_rs > le {
                            push_link(
                                &mut links,
                                Side::Left,
                                le,
                                Side::Right,
                                lt + lh,
                                le == el,
                                false,
                                false,
                                Some(le),
                            );
                        }
                    }
                    (None, Some((rs, re, rvis_i, rvie_i))) => {
                        if el < rs {
                            push_link(
                                &mut links,
                                Side::Right,
                                rs,
                                Side::Left,
                                lt - 1,
                                rvis_i == sr,
                                false,
                                false,
                                Some((rs - 1).max(lt)),
                            );
                        } else if sl > re {
                            push_link(
                                &mut links,
                                Side::Right,
                                re,
                                Side::Left,
                                lt + lh,
                                rvie_i == er,
                                false,
                                false,
                                Some(re),
                            );
                        }
                    }
                    (None, None) => continue,
                }

                projected.push(ProjectedPath {
                    kind: HunkKind::Change,
                    chunk: p.chunk,
                    group_id,
                    origin_side: Side::Left,
                    target_side: Side::Right,
                    origin_display_row: sl,
                    triangle_display_row: sl,
                    synthetic_origin: false,
                    triangle_glyph: ' ',
                    connect_tail_on_triangle_row: false,
                    hide_triangle: false,
                    suppress_tail: false,
                    viewport_solid_start: solid.map(|s| s.0),
                    viewport_solid_end: solid.map(|s| s.1),
                    viewport_change_links: links,
                    viewport_change_edges: edges,
                    overflow_hidden: false,
                });
            }
        }
    }

    projected
}

fn route_edge_col(side: Side, core_width: usize) -> usize {
    match side {
        Side::Left => 0,
        Side::Right => core_width.saturating_sub(1),
    }
}

fn route_preferred_columns(route: &Route, core_width: usize) -> Vec<usize> {
    if core_width == 0 {
        return Vec::new();
    }
    let mut min_col = 0usize;
    let max_col = if core_width > 2 {
        core_width - 2
    } else {
        core_width - 1
    };
    let has_vertical_span = (route.source_row - route.target_row).abs() > 1
        || route.include_source_pipe
        || route.include_target_pipe;
    if has_vertical_span
        && ((route.source_visible && !route.suppress_source && route.source_side == Side::Left)
            || (route.target_visible && !route.suppress_target && route.target_side == Side::Left))
        && min_col < max_col
    {
        min_col += 1;
    }
    if route.avoid_change_inner_rail && min_col < max_col {
        min_col += 1;
    }
    if max_col < min_col {
        return Vec::new();
    }

    let mut cols: Vec<usize> = (min_col..=max_col).collect();
    if route.shared_visible_endpoint
        && route.direction > 0
        && route.source_side == Side::Right
        && route.target_side == Side::Left
    {
        cols.reverse();
    }
    cols
}

fn build_route_segments(route: &Route, rail_col: usize, core_width: usize) -> Vec<RouteSegment> {
    let mut segments = Vec::new();
    let source_edge_col = route_edge_col(route.source_side, core_width);
    let target_edge_col = route_edge_col(route.target_side, core_width);

    let add_horizontal = |segs: &mut Vec<RouteSegment>, side: Side, row: isize| match side {
        Side::Left => {
            if rail_col > 0 {
                segs.push(RouteSegment::Horizontal {
                    row,
                    start_col: 0,
                    end_col: rail_col - 1,
                    side: SegmentSide::Left,
                });
            }
        }
        Side::Right => {
            if rail_col + 1 < core_width {
                segs.push(RouteSegment::Horizontal {
                    row,
                    start_col: rail_col + 1,
                    end_col: core_width - 1,
                    side: SegmentSide::Right,
                });
            }
        }
    };

    let ensure_visible_stub = |segs: &mut Vec<RouteSegment>| {
        if !segs.is_empty() || core_width == 0 {
            return;
        }
        if route.source_visible && !route.suppress_source {
            segs.push(RouteSegment::Horizontal {
                row: route.source_row,
                start_col: source_edge_col,
                end_col: source_edge_col,
                side: match route.source_side {
                    Side::Left => SegmentSide::Left,
                    Side::Right => SegmentSide::Right,
                },
            });
        } else if route.target_visible && !route.suppress_target {
            segs.push(RouteSegment::Horizontal {
                row: route.target_row,
                start_col: target_edge_col,
                end_col: target_edge_col,
                side: match route.target_side {
                    Side::Left => SegmentSide::Left,
                    Side::Right => SegmentSide::Right,
                },
            });
        }
    };

    if route.source_row == route.target_row {
        if route.source_visible
            && route.target_visible
            && !route.suppress_source
            && !route.suppress_target
        {
            segments.push(RouteSegment::Horizontal {
                row: route.source_row,
                start_col: source_edge_col.min(target_edge_col),
                end_col: source_edge_col.max(target_edge_col),
                side: SegmentSide::Both,
            });
        } else {
            if route.source_visible && !route.suppress_source {
                add_horizontal(&mut segments, route.source_side, route.source_row);
            }
            if route.target_visible && !route.suppress_target {
                add_horizontal(&mut segments, route.target_side, route.target_row);
            }
        }
        ensure_visible_stub(&mut segments);
        return segments;
    }

    if route.source_visible && !route.suppress_source {
        add_horizontal(&mut segments, route.source_side, route.source_row);
    }
    if route.target_visible && !route.suppress_target {
        add_horizontal(&mut segments, route.target_side, route.target_row);
    }

    if !route.no_vertical {
        let (v_start, v_end) = rail_span(
            route.source_row,
            route.target_row,
            route.include_source_pipe,
            route.include_target_pipe,
        );
        if v_end >= v_start {
            segments.push(RouteSegment::Vertical {
                start_row: v_start,
                end_row: v_end,
                col: rail_col,
            });
        }
    }

    ensure_visible_stub(&mut segments);
    segments
}

fn route_has_endpoint(route: &Route, side: Side, row: isize) -> bool {
    (route.source_side == side && route.source_row == row && route.source_visible)
        || (route.target_side == side && route.target_row == row && route.target_visible)
}

fn route_endpoint_on_row(route: &Route, row: isize) -> bool {
    route_has_endpoint(route, Side::Left, row) || route_has_endpoint(route, Side::Right, row)
}

fn routes_can_share_cell(
    routes: &[Route],
    route_idx: usize,
    owner_idx: usize,
    row: isize,
    seg_side: Option<SegmentSide>,
) -> bool {
    if owner_idx == route_idx || routes[owner_idx].group_id == routes[route_idx].group_id {
        return true;
    }
    let Some(side) = seg_side else {
        return false;
    };
    let r = &routes[route_idx];
    let o = &routes[owner_idx];
    match side {
        SegmentSide::Both => route_endpoint_on_row(r, row) && route_endpoint_on_row(o, row),
        SegmentSide::Left => {
            route_has_endpoint(r, Side::Left, row) && route_has_endpoint(o, Side::Left, row)
        }
        SegmentSide::Right => {
            route_has_endpoint(r, Side::Right, row) && route_has_endpoint(o, Side::Right, row)
        }
    }
}

fn route_collides(
    routes: &[Route],
    route_idx: usize,
    segments: &[RouteSegment],
    occupied: &HashMap<(isize, usize), usize>,
) -> bool {
    let check_cell = |row: isize, col: usize, seg_side: Option<SegmentSide>| -> bool {
        let lo = col.saturating_sub(1);
        let hi = col + 1;
        for c in lo..=hi {
            if let Some(&owner_idx) = occupied.get(&(row, c)) {
                if !routes_can_share_cell(routes, route_idx, owner_idx, row, seg_side) {
                    return true;
                }
            }
        }
        false
    };

    for seg in segments {
        match *seg {
            RouteSegment::Horizontal {
                row,
                start_col,
                end_col,
                side,
                ..
            } => {
                for col in start_col..=end_col {
                    if check_cell(row, col, Some(side)) {
                        return true;
                    }
                }
            }
            RouteSegment::Vertical {
                start_row,
                end_row,
                col,
                ..
            } => {
                for row in start_row..=end_row {
                    if check_cell(row, col, None) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn reserve_segments(
    segments: &[RouteSegment],
    occupied: &mut HashMap<(isize, usize), usize>,
    route_idx: usize,
    marks: Option<&mut Vec<(isize, usize)>>,
) {
    let mut marks = marks;
    for seg in segments {
        match *seg {
            RouteSegment::Horizontal {
                row,
                start_col,
                end_col,
                ..
            } => {
                for col in start_col..=end_col {
                    if let std::collections::hash_map::Entry::Vacant(e) = occupied.entry((row, col))
                    {
                        e.insert(route_idx);
                        if let Some(m) = marks.as_deref_mut() {
                            m.push((row, col));
                        }
                    }
                }
            }
            RouteSegment::Vertical {
                start_row,
                end_row,
                col,
                ..
            } => {
                for row in start_row..=end_row {
                    if let std::collections::hash_map::Entry::Vacant(e) = occupied.entry((row, col))
                    {
                        e.insert(route_idx);
                        if let Some(m) = marks.as_deref_mut() {
                            m.push((row, col));
                        }
                    }
                }
            }
        }
    }
}

fn unreserve_segments(occupied: &mut HashMap<(isize, usize), usize>, marks: &[(isize, usize)]) {
    for &key in marks.iter().rev() {
        occupied.remove(&key);
    }
}

fn route_dock_row(route: &Route) -> isize {
    if route.direction < 0 {
        route.source_row.min(route.target_row)
    } else if route.direction > 0 {
        route.source_row.max(route.target_row)
    } else {
        route.source_row
    }
}

fn route_offscreen_distance(route: &Route, vp_top: isize, vp_height: isize) -> isize {
    let vp_end = vp_top + vp_height - 1;
    let dist = |row: isize| {
        if row < vp_top {
            vp_top - row
        } else if row > vp_end {
            row - vp_end
        } else {
            0
        }
    };
    dist(route.source_row).max(dist(route.target_row))
}

fn build_routes_from_projected(
    projected: &[ProjectedPath],
    viewport_topline: isize,
) -> Vec<Route> {
    let mut routes = Vec::new();

    for (path_idx, p) in projected.iter().enumerate() {
        match p.kind {
            HunkKind::Add | HunkKind::Delete => {
                let origin_row = p.origin_display_row;
                let triangle_row = p.triangle_display_row;
                let dir: i8 = if triangle_row > origin_row {
                    1
                } else if triangle_row < origin_row {
                    -1
                } else {
                    0
                };
                let has_vertical = (triangle_row - origin_row).abs() > 1
                    || (p.connect_tail_on_triangle_row && triangle_row < origin_row);
                let mut target_row = triangle_row;
                if has_vertical && dir != 0 {
                    target_row = triangle_row - dir as isize;
                    if p.connect_tail_on_triangle_row && triangle_row < origin_row {
                        target_row = triangle_row;
                    }
                }
                if p.kind == HunkKind::Delete
                    && p.target_side == Side::Left
                    && p.triangle_glyph == '◤'
                    && triangle_row == origin_row + 1
                {
                    target_row = (triangle_row - 1).max(1);
                }
                if p.kind == HunkKind::Add
                    && p.target_side == Side::Right
                    && p.triangle_glyph == '◥'
                    && triangle_row == origin_row + 1
                {
                    target_row = (triangle_row - 1).max(1);
                }

                let direction: i8 = if target_row > origin_row {
                    1
                } else if target_row < origin_row {
                    -1
                } else {
                    0
                };
                let order = routes.len() + 1;
                routes.push(Route {
                    kind: p.kind,
                    path_idx,
                    link_idx: None,
                    chunk: p.chunk,
                    group_id: p.group_id,
                    order,
                    source_side: p.origin_side,
                    source_row: origin_row,
                    source_visible: !p.synthetic_origin,
                    target_side: p.target_side,
                    target_row,
                    target_visible: !p.hide_triangle,
                    suppress_source: p.synthetic_origin,
                    suppress_target: p.suppress_tail,
                    include_source_pipe: (p.connect_tail_on_triangle_row
                        && triangle_row < origin_row)
                        || (p.suppress_tail && direction < 0),
                    include_target_pipe: (has_vertical && direction > 0) || p.suppress_tail,
                    avoid_change_inner_rail: false,
                    no_vertical: false,
                    shared_visible_endpoint: false,
                    direction,
                    vertical_span: None,
                    rail_col: None,
                    segments: Vec::new(),
                });
            }
            HunkKind::Change => {
                for (link_idx, link) in p.viewport_change_links.iter().enumerate() {
                    let from_row = if link.from_visible {
                        link.underline_row.unwrap_or_else(|| {
                            endpoint_underline_row(
                                link.from_side,
                                link.from_row,
                                link.from_glyph,
                                viewport_topline,
                            )
                        })
                    } else {
                        endpoint_underline_row(
                            link.from_side,
                            link.from_row,
                            link.from_glyph,
                            viewport_topline,
                        )
                    };
                    let to_row = if link.to_visible {
                        link.underline_row.unwrap_or_else(|| {
                            endpoint_underline_row(
                                link.to_side,
                                link.to_row,
                                link.to_glyph,
                                viewport_topline,
                            )
                        })
                    } else {
                        endpoint_underline_row(
                            link.to_side,
                            link.to_row,
                            link.to_glyph,
                            viewport_topline,
                        )
                    };
                    let avoid_inner = (link.from_visible
                        && link.from_side == Side::Left
                        && link.from_glyph == '◤')
                        || (link.to_visible
                            && link.to_side == Side::Left
                            && link.to_glyph == '◤');
                    let direction: i8 = if to_row > from_row {
                        1
                    } else if to_row < from_row {
                        -1
                    } else {
                        0
                    };
                    let order = routes.len() + 1;
                    routes.push(Route {
                        kind: HunkKind::Change,
                        path_idx,
                        link_idx: Some(link_idx),
                        chunk: p.chunk,
                        group_id: p.group_id,
                        order,
                        source_side: link.from_side,
                        source_row: from_row,
                        source_visible: link.from_visible,
                        target_side: link.to_side,
                        target_row: to_row,
                        target_visible: link.to_visible,
                        suppress_source: !link.from_visible,
                        suppress_target: !link.to_visible,
                        include_source_pipe: from_row != link.from_row,
                        include_target_pipe: true,
                        avoid_change_inner_rail: avoid_inner,
                        no_vertical: link.no_vertical,
                        shared_visible_endpoint: false,
                        direction,
                        vertical_span: None,
                        rail_col: None,
                        segments: Vec::new(),
                    });
                }
            }
        }
    }

    // Avoid inner-left rail on right->left routes when any change route is active.
    let has_change_route = routes.iter().any(|r| r.kind == HunkKind::Change);
    if has_change_route {
        for r in &mut routes {
            if r.kind != HunkKind::Change
                && r.source_side == Side::Right
                && r.target_side == Side::Left
            {
                r.avoid_change_inner_rail = true;
            }
        }
    }

    // Suppress target horizontal on split-wedge add routes sharing an origin with a same-row add.
    let mut same_row_add_origins: HashMap<(usize, isize), bool> = HashMap::new();
    for r in &routes {
        if r.kind == HunkKind::Add
            && r.source_side == Side::Left
            && r.target_side == Side::Right
            && r.source_row == r.target_row
        {
            same_row_add_origins.insert((r.group_id, r.source_row), true);
        }
    }
    for r in &mut routes {
        if r.kind == HunkKind::Add
            && r.source_side == Side::Left
            && r.target_side == Side::Right
            && r.target_row == r.source_row + 1
            && same_row_add_origins.contains_key(&(r.group_id, r.source_row))
        {
            r.suppress_target = true;
        }
    }

    // Mark shared visible endpoints so downward right->left routes prefer outer columns.
    let mut ep_counts: HashMap<(Side, isize), usize> = HashMap::new();
    for r in &routes {
        if r.source_visible {
            *ep_counts.entry((r.source_side, r.source_row)).or_insert(0) += 1;
        }
        if r.target_visible {
            *ep_counts.entry((r.target_side, r.target_row)).or_insert(0) += 1;
        }
    }
    for r in &mut routes {
        let sc = if r.source_visible {
            ep_counts.get(&(r.source_side, r.source_row)).copied().unwrap_or(0)
        } else {
            0
        };
        let tc = if r.target_visible {
            ep_counts.get(&(r.target_side, r.target_row)).copied().unwrap_or(0)
        } else {
            0
        };
        r.shared_visible_endpoint = sc > 1 || tc > 1;
    }

    // Sort by route_priority (matches connector/init.lua:1055-1097).
    routes.sort_by(|a, b| {
        if a.direction != b.direction {
            if a.direction == 0 {
                return std::cmp::Ordering::Greater;
            }
            if b.direction == 0 {
                return std::cmp::Ordering::Less;
            }
            return a.direction.cmp(&b.direction);
        }
        let a_hid = usize::from(!a.source_visible) + usize::from(!a.target_visible);
        let b_hid = usize::from(!b.source_visible) + usize::from(!b.target_visible);
        if a_hid != b_hid {
            return a_hid.cmp(&b_hid);
        }
        if a.direction < 0 {
            let a_top = a.source_row.min(a.target_row);
            let b_top = b.source_row.min(b.target_row);
            if a_top != b_top {
                return a_top.cmp(&b_top);
            }
        } else if a.direction > 0 {
            let a_bot = a.source_row.max(a.target_row);
            let b_bot = b.source_row.max(b.target_row);
            if a_bot != b_bot {
                return b_bot.cmp(&a_bot);
            }
        } else if a.source_row != b.source_row {
            return a.source_row.cmp(&b.source_row);
        }
        if a.target_row != b.target_row {
            return a.target_row.cmp(&b.target_row);
        }
        a.order.cmp(&b.order)
    });

    routes
}

fn prune_overflow_routes(
    mut routes: Vec<Route>,
    cap: usize,
    vp_top: isize,
    vp_height: isize,
    active_chunk: Option<usize>,
) -> (Vec<Route>, Vec<(usize, Option<usize>)>) {
    if cap == 0 {
        let hidden = routes.iter().map(|r| (r.path_idx, r.link_idx)).collect();
        return (Vec::new(), hidden);
    }

    let mut vertical_indices = Vec::new();
    for (idx, r) in routes.iter_mut().enumerate() {
        if r.source_row != r.target_row && !r.no_vertical {
            let (s, e) = rail_span(
                r.source_row,
                r.target_row,
                r.include_source_pipe,
                r.include_target_pipe,
            );
            if e >= s {
                r.vertical_span = Some((s, e));
                vertical_indices.push(idx);
            }
        }
    }

    if vertical_indices.len() <= cap {
        return (routes, Vec::new());
    }

    let mut active_by_row: HashMap<isize, Vec<usize>> = HashMap::new();
    let mut count_by_row: HashMap<isize, usize> = HashMap::new();
    for &idx in &vertical_indices {
        if let Some((s, e)) = routes[idx].vertical_span {
            // Clamp huge offscreen vertical spans to a generous band around viewport
            // so a 500k-line scroll jump never allocates 500k HashMap entries.
            let lo = s.max(vp_top - vp_height * 2);
            let hi = e.min(vp_top + vp_height * 3);
            for row in lo..=hi {
                active_by_row.entry(row).or_default().push(idx);
                *count_by_row.entry(row).or_insert(0) += 1;
            }
        }
    }

    let mut hidden_flags = vec![false; routes.len()];
    let mut hidden = Vec::new();

    loop {
        let mut overflow_row = None;
        for &idx in &vertical_indices {
            if hidden_flags[idx] {
                continue;
            }
            if let Some((s, e)) = routes[idx].vertical_span {
                let lo = s.max(vp_top - vp_height * 2);
                let hi = e.min(vp_top + vp_height * 3);
                for row in lo..=hi {
                    if count_by_row.get(&row).copied().unwrap_or(0) > cap {
                        overflow_row = Some(row);
                        break;
                    }
                }
            }
            if overflow_row.is_some() {
                break;
            }
        }

        let Some(row) = overflow_row else { break };
        let mut candidates: Vec<usize> = active_by_row
            .get(&row)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&i| !hidden_flags[i])
            .collect();
        if candidates.is_empty() {
            break;
        }

        candidates.sort_by(|&ai, &bi| {
            let a = &routes[ai];
            let b = &routes[bi];
            let a_active = active_chunk == Some(a.chunk);
            let b_active = active_chunk == Some(b.chunk);
            if a_active != b_active {
                // Non-active routes come FIRST so active chunk is hidden last.
                return a_active.cmp(&b_active);
            }
            let ad = route_offscreen_distance(a, vp_top, vp_height);
            let bd = route_offscreen_distance(b, vp_top, vp_height);
            if ad != bd {
                return bd.cmp(&ad);
            }
            let ah = usize::from(!a.source_visible || !a.target_visible);
            let bh = usize::from(!b.source_visible || !b.target_visible);
            if ah != bh {
                return bh.cmp(&ah);
            }
            let ar = route_dock_row(a);
            let br = route_dock_row(b);
            if ar != br {
                if a.direction < 0 && b.direction < 0 {
                    return ar.cmp(&br);
                } else if a.direction > 0 && b.direction > 0 {
                    return br.cmp(&ar);
                }
                return ar.cmp(&br);
            }
            b.order.cmp(&a.order)
        });

        let victim = candidates[0];
        hidden_flags[victim] = true;
        hidden.push((routes[victim].path_idx, routes[victim].link_idx));
        if let Some((s, e)) = routes[victim].vertical_span {
            let lo = s.max(vp_top - vp_height * 2);
            let hi = e.min(vp_top + vp_height * 3);
            for r in lo..=hi {
                if let Some(c) = count_by_row.get_mut(&r) {
                    *c = c.saturating_sub(1);
                }
            }
        }
    }

    if hidden.is_empty() {
        return (routes, hidden);
    }
    let visible = routes
        .into_iter()
        .enumerate()
        .filter_map(|(i, r)| (!hidden_flags[i]).then_some(r))
        .collect();
    (visible, hidden)
}

fn plan_routes_at_width(
    projected: &[ProjectedPath],
    core_width: usize,
    vp_top: isize,
    vp_height: isize,
    max_visible_routes: usize,
    active_chunk: Option<usize>,
    backtrack_limit: usize,
) -> RoutePlan {
    let core_width = core_width.max(1);
    let raw_routes = build_routes_from_projected(projected, vp_top);
    let (mut routes, mut hidden) =
        prune_overflow_routes(raw_routes, max_visible_routes, vp_top, vp_height, active_chunk);

    // Precompute preferred columns & segment memo for each route.
    let preferred: Vec<Vec<usize>> = routes
        .iter()
        .map(|r| route_preferred_columns(r, core_width))
        .collect();
    let seg_memo: Vec<HashMap<usize, Vec<RouteSegment>>> = routes
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let mut m = HashMap::with_capacity(preferred[i].len());
            for &col in &preferred[i] {
                m.insert(col, build_route_segments(r, col, core_width));
            }
            m
        })
        .collect();

    let skip_lookahead = routes.len() <= 3;

    let remaining_have_candidate =
        |routes: &[Route], start_idx: usize, occupied: &HashMap<(isize, usize), usize>| -> bool {
            if skip_lookahead {
                return true;
            }
            for ci in start_idx..routes.len() {
                let mut has_cand = false;
                for &col in &preferred[ci] {
                    let segs = &seg_memo[ci][&col];
                    if !route_collides(routes, ci, segs, occupied) {
                        has_cand = true;
                        break;
                    }
                }
                if !has_cand {
                    return false;
                }
            }
            true
        };

    let solve_greedy = |routes: &mut [Route]| -> (bool, Vec<usize>) {
        let mut occupied: HashMap<(isize, usize), usize> = HashMap::new();
        for r in routes.iter_mut() {
            r.rail_col = None;
            r.segments.clear();
        }
        let mut unplaced = Vec::new();
        for ri in 0..routes.len() {
            let mut placed = false;
            for &col in &preferred[ri] {
                let segs = &seg_memo[ri][&col];
                if !route_collides(routes, ri, segs, &occupied) {
                    let mut marks = Vec::new();
                    reserve_segments(segs, &mut occupied, ri, Some(&mut marks));
                    let ok = remaining_have_candidate(routes, ri + 1, &occupied);
                    unreserve_segments(&mut occupied, &marks);
                    if ok {
                        routes[ri].rail_col = Some(col);
                        routes[ri].segments = segs.clone();
                        reserve_segments(segs, &mut occupied, ri, None);
                        placed = true;
                        break;
                    }
                }
            }
            if !placed {
                for &col in &preferred[ri] {
                    let segs = &seg_memo[ri][&col];
                    if !route_collides(routes, ri, segs, &occupied) {
                        routes[ri].rail_col = Some(col);
                        routes[ri].segments = segs.clone();
                        reserve_segments(segs, &mut occupied, ri, None);
                        placed = true;
                        break;
                    }
                }
            }
            if !placed {
                unplaced.push(ri);
            }
        }
        (unplaced.is_empty(), unplaced)
    };

    let (mut success, _) = solve_greedy(&mut routes);

    if !success {
        // Bounded backtracking solver.
        let mut occupied: HashMap<(isize, usize), usize> = HashMap::new();
        for r in &mut routes {
            r.rail_col = None;
            r.segments.clear();
        }
        let mut steps = 0usize;
        #[allow(clippy::too_many_arguments)]
        fn backtrack(
            idx: usize,
            routes: &mut [Route],
            preferred: &[Vec<usize>],
            seg_memo: &[HashMap<usize, Vec<RouteSegment>>],
            occupied: &mut HashMap<(isize, usize), usize>,
            steps: &mut usize,
            limit: usize,
        ) -> bool {
            *steps += 1;
            if *steps > limit {
                return false;
            }
            if idx >= routes.len() {
                return true;
            }
            for &col in &preferred[idx] {
                let segs = &seg_memo[idx][&col];
                if !route_collides(routes, idx, segs, occupied) {
                    let mut marks = Vec::new();
                    reserve_segments(segs, occupied, idx, Some(&mut marks));
                    routes[idx].rail_col = Some(col);
                    routes[idx].segments = segs.clone();
                    if backtrack(idx + 1, routes, preferred, seg_memo, occupied, steps, limit) {
                        return true;
                    }
                    routes[idx].rail_col = None;
                    routes[idx].segments.clear();
                    unreserve_segments(occupied, &marks);
                }
            }
            false
        }
        success = backtrack(
            0,
            &mut routes,
            &preferred,
            &seg_memo,
            &mut occupied,
            &mut steps,
            backtrack_limit,
        );
    }

    if !success {
        let (_, unplaced) = solve_greedy(&mut routes);
        if !unplaced.is_empty() {
            let mut drop_flags = vec![false; routes.len()];
            for idx in unplaced {
                drop_flags[idx] = true;
                hidden.push((routes[idx].path_idx, routes[idx].link_idx));
            }
            routes = routes
                .into_iter()
                .enumerate()
                .filter_map(|(i, r)| (!drop_flags[i]).then_some(r))
                .collect();
        }
    }

    RoutePlan {
        routes,
        hidden,
        success,
    }
}

/// Stretch a narrow-width plan's right/both horizontals out to `core_width`
/// (`connector/width.lua::stretch_plan_to_core`).
fn stretch_plan_to_core(mut plan: RoutePlan, planned_width: usize, core_width: usize) -> RoutePlan {
    if core_width <= planned_width {
        return plan;
    }
    let planned_edge = planned_width - 1;
    let core_edge = core_width - 1;
    for r in &mut plan.routes {
        for seg in &mut r.segments {
            if let RouteSegment::Horizontal {
                start_col,
                end_col,
                side,
                ..
            } = seg
            {
                if matches!(side, SegmentSide::Right | SegmentSide::Both)
                    && *end_col == planned_edge
                {
                    if *start_col == planned_edge {
                        *start_col = core_edge;
                    }
                    *end_col = core_edge;
                }
            }
        }
    }
    plan
}

fn solve_with_cascade(
    projected: &[ProjectedPath],
    spec: &CellConnectorSpec,
) -> RoutePlan {
    let vp_top = spec.left_topline.max(1) as isize;
    let vp_height = spec.rows.max(1) as isize;
    let core_w = spec.core_width.max(1);

    let mut plan = plan_routes_at_width(
        projected,
        core_w,
        vp_top,
        vp_height,
        spec.max_visible_routes,
        spec.active_chunk,
        LIVE_BACKTRACK_LIMIT,
    );
    if plan.success {
        return plan;
    }

    // Near-core widths often solve immediately when a wide search tree thrashes.
    let min_w = MIN_CONNECTOR_CORE_WIDTH.min(core_w);
    if core_w > min_w {
        let low = min_w.max(core_w.saturating_sub(3));
        for w in (low..core_w).rev() {
            let near = plan_routes_at_width(
                projected,
                w,
                vp_top,
                vp_height,
                spec.max_visible_routes,
                spec.active_chunk,
                LIVE_BACKTRACK_LIMIT,
            );
            if near.success {
                return stretch_plan_to_core(near, w, core_w);
            }
            if near.routes.len() > plan.routes.len() {
                plan = stretch_plan_to_core(near, w, core_w);
            }
        }

        // Upward width search from min_w with generous backtrack budget.
        for w in min_w..=core_w {
            let retry = plan_routes_at_width(
                projected,
                w,
                vp_top,
                vp_height,
                spec.max_visible_routes,
                spec.active_chunk,
                WIDTH_SEARCH_BACKTRACK_LIMIT,
            );
            if retry.success {
                return stretch_plan_to_core(retry, w, core_w);
            }
            if retry.routes.len() > plan.routes.len() {
                plan = stretch_plan_to_core(retry, w, core_w);
            }
        }
    }

    plan
}

/// Project, route, and render a cell-based connector gutter for the given hunks
/// and viewport specification.
///
/// The returned [`CellConnectorFrame`] has width `spec.core_width.max(1) + 2`:
/// column `0` is the screen-left wedge column, columns `1..=core_width` are the
/// rail/underline core, and column `core_width + 1` is the screen-right wedge
/// column.
pub fn render_cell_connector_frame(
    hunks: &[Hunk],
    spec: &CellConnectorSpec,
) -> CellConnectorFrame {
    let base = build_base_paths(hunks);
    render_cell_connector_from_paths(&base, spec)
}

/// Render a [`CellConnectorFrame`] from precomputed [`BasePath`]s (avoids
/// rebuilding base paths on every scroll frame).
pub fn render_cell_connector_from_paths(
    base_paths: &[BasePath],
    spec: &CellConnectorSpec,
) -> CellConnectorFrame {
    let core_w = spec.core_width.max(1);
    let total_w = core_w + 2;
    let rows = spec.rows;
    let mut frame = CellConnectorFrame {
        rows,
        core_width: core_w,
        total_width: total_w,
        cells: vec![ConnectorCell::default(); rows * total_w],
        solved_cleanly: true,
    };
    if rows == 0 {
        return frame;
    }

    let lt = spec.left_topline.max(1) as isize;
    let rt = spec.right_topline.max(1) as isize;
    let mut projected = project_for_toplines(base_paths, spec.left_topline, spec.right_topline, rows, rows);
    let plan = solve_with_cascade(&projected, spec);
    frame.solved_cleanly = plan.success;

    // Stamp hidden flags onto projected paths / change links from the winning plan.
    for &(path_idx, link_idx) in &plan.hidden {
        if let Some(p) = projected.get_mut(path_idx) {
            if let Some(li) = link_idx {
                if let Some(link) = p.viewport_change_links.get_mut(li) {
                    link.overflow_hidden = true;
                }
            } else {
                p.overflow_hidden = true;
            }
        }
    }

    let row_to_screen = |conn_row: isize| -> Option<usize> {
        let r = conn_row - lt;
        if r >= 0 && (r as usize) < rows {
            Some(r as usize)
        } else {
            None
        }
    };

    let left_wedge_col = if spec.mirror_sides { total_w - 1 } else { 0 };
    let right_wedge_col = if spec.mirror_sides { 0 } else { total_w - 1 };

    let core_to_screen_col = |c: usize| -> usize {
        let mapped = if spec.mirror_sides {
            core_w - 1 - c
        } else {
            c
        };
        1 + mapped
    };

    // 1. Solid change corridors fill the entire gutter (both wedges + core) seamlessly.
    for p in &projected {
        if p.kind == HunkKind::Change {
            if let (Some(s), Some(e)) = (p.viewport_solid_start, p.viewport_solid_end) {
                let active = spec.active_chunk == Some(p.chunk);
                let color_kind = map_color_kind(HunkKind::Change, spec.mirror_colors);
                for conn_row in s..=e {
                    if let Some(sr) = row_to_screen(conn_row) {
                        for col in 0..total_w {
                            if let Some(cell) = frame.cell_mut(sr, col) {
                                cell.bg_kind = Some(color_kind);
                                cell.active |= active;
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Origin underline spacers in the wedge columns (matching render.lua:1142-1163 & 1226-1235).
    //    For same-row adds, also extend the underline into the right wedge col.
    let mut add_origin_same_row: HashMap<isize, bool> = HashMap::new();
    for p in &projected {
        if p.kind == HunkKind::Add
            && !p.hide_triangle
            && !p.overflow_hidden
            && !p.synthetic_origin
            && p.triangle_display_row == p.origin_display_row
        {
            add_origin_same_row.insert(p.origin_display_row, true);
        }
    }

    for p in base_paths {
        let active = spec.active_chunk == Some(p.chunk);
        match p.kind {
            HunkKind::Add if !p.synthetic_origin => {
                if let Some(orig_l) = p.origin_left_index {
                    let conn_row = orig_l as isize;
                    if let Some(sr) = row_to_screen(conn_row) {
                        let color_kind = map_color_kind(HunkKind::Add, spec.mirror_colors);
                        if let Some(cell) = frame.cell_mut(sr, left_wedge_col) {
                            cell.ul_kind = Some(color_kind);
                            cell.fg_kind = cell.fg_kind.or(Some(color_kind));
                            cell.active |= active;
                        }
                        if add_origin_same_row.contains_key(&conn_row) {
                            if let Some(cell) = frame.cell_mut(sr, right_wedge_col) {
                                cell.ul_kind = Some(color_kind);
                                cell.fg_kind = cell.fg_kind.or(Some(color_kind));
                                cell.active |= active;
                            }
                        }
                    }
                }
            }
            HunkKind::Delete if !p.synthetic_origin => {
                if let Some(orig_r) = p.origin_right_index {
                    let conn_row = lt + (orig_r as isize - rt);
                    if let Some(sr) = row_to_screen(conn_row) {
                        let color_kind = map_color_kind(HunkKind::Delete, spec.mirror_colors);
                        if let Some(cell) = frame.cell_mut(sr, right_wedge_col) {
                            cell.ul_kind = Some(color_kind);
                            cell.fg_kind = cell.fg_kind.or(Some(color_kind));
                            cell.active |= active;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // 3. Change wedges (edges + visible link endpoints).
    for p in &projected {
        if p.kind != HunkKind::Change {
            continue;
        }
        let active = spec.active_chunk == Some(p.chunk);
        let color_kind = map_color_kind(HunkKind::Change, spec.mirror_colors);
        let mut paint_wedge = |side: Side, row: isize, glyph: char| {
            let Some(sr) = row_to_screen(row) else {
                return;
            };
            let col = match side {
                Side::Left => left_wedge_col,
                Side::Right => right_wedge_col,
            };
            let g = map_display_glyph(glyph, spec.mirror_sides, spec.wedge_style);
            if let Some(cell) = frame.cell_mut(sr, col) {
                cell.glyph = g;
                cell.fg_kind = Some(color_kind);
                cell.bold = true;
                cell.active |= active;
            }
        };

        for edge in &p.viewport_change_edges {
            paint_wedge(edge.side, edge.row, edge.glyph);
        }
        for link in &p.viewport_change_links {
            if !link.overflow_hidden {
                if link.from_visible {
                    paint_wedge(link.from_side, link.from_row, link.from_glyph);
                }
                if link.to_visible {
                    paint_wedge(link.to_side, link.to_row, link.to_glyph);
                }
            }
        }
    }

    // 4. Add / Delete triangles in the wedge columns.
    for p in &projected {
        if !matches!(p.kind, HunkKind::Add | HunkKind::Delete)
            || p.hide_triangle
            || p.overflow_hidden
        {
            continue;
        }
        let active = spec.active_chunk == Some(p.chunk);
        let color_kind = map_color_kind(p.kind, spec.mirror_colors);
        let Some(sr) = row_to_screen(p.triangle_display_row) else {
            continue;
        };
        let col = match p.target_side {
            Side::Left => left_wedge_col,
            Side::Right => right_wedge_col,
        };
        let g = map_display_glyph(p.triangle_glyph, spec.mirror_sides, spec.wedge_style);
        let add_underline = p.kind == HunkKind::Add
            && (p.triangle_display_row == p.origin_display_row || p.connect_tail_on_triangle_row);
        if let Some(cell) = frame.cell_mut(sr, col) {
            cell.glyph = g;
            cell.fg_kind = Some(color_kind);
            cell.bold = true;
            cell.active |= active;
            if add_underline {
                cell.ul_kind = Some(color_kind);
            }
        }
    }

    // 5. Planned core segments: horizontal underlines + vertical rails (`│`).
    //    Always combine over existing `bg_kind` so crossing routes decorate a
    //    solid change corridor instead of punching a dark gap through it.
    for route in &plan.routes {
        let active = spec.active_chunk == Some(route.chunk);
        let color_kind = map_color_kind(route.kind, spec.mirror_colors);
        for seg in &route.segments {
            match *seg {
                RouteSegment::Horizontal {
                    row,
                    start_col,
                    end_col,
                    ..
                } => {
                    let Some(sr) = row_to_screen(row) else {
                        continue;
                    };
                    for c in start_col..=end_col.min(core_w - 1) {
                        let sc = core_to_screen_col(c);
                        if let Some(cell) = frame.cell_mut(sr, sc) {
                            cell.ul_kind = Some(color_kind);
                            if cell.glyph == ' ' {
                                cell.fg_kind = Some(color_kind);
                            }
                            cell.active |= active;
                        }
                    }
                }
                RouteSegment::Vertical {
                    start_row,
                    end_row,
                    col,
                    ..
                } => {
                    if col >= core_w {
                        continue;
                    }
                    let sc = core_to_screen_col(col);
                    let lo = start_row.max(lt);
                    let hi = end_row.min(lt + rows as isize - 1);
                    for conn_row in lo..=hi {
                        if let Some(sr) = row_to_screen(conn_row) {
                            if let Some(cell) = frame.cell_mut(sr, sc) {
                                cell.glyph = '│';
                                cell.fg_kind = Some(color_kind);
                                cell.bold = true;
                                cell.active |= active;
                            }
                        }
                    }
                }
            }
        }
    }

    frame
}

#[cfg(test)]
mod tests {
    use diffbandit_diff::{compute_hunks, DiffOptions};

    use super::*;

    #[test]
    fn addition_renders_underline_and_right_wedge() {
        let left = "a\nb\nc\nd\n";
        let right = "a\nb\nX1\nX2\nc\nd\n";
        let hunks = compute_hunks(left, right, DiffOptions::default());
        let frame = render_cell_connector_frame(&hunks, &CellConnectorSpec::new(1, 1, 8, 3));
        assert!(frame.solved_cleanly);
        // Row 1 (line 2, origin): left wedge + core have Add underline.
        assert_eq!(frame.cell(1, 0).unwrap().ul_kind, Some(HunkKind::Add));
        assert_eq!(frame.cell(1, 1).unwrap().ul_kind, Some(HunkKind::Add));
        assert_eq!(frame.cell(1, 3).unwrap().ul_kind, Some(HunkKind::Add));
        // Row 2 (line 3, first added row): right wedge carries ◥ in Add color, no bg fill.
        let tri = frame.cell(2, 4).unwrap();
        assert_eq!(tri.glyph, '◥');
        assert_eq!(tri.fg_kind, Some(HunkKind::Add));
        assert_eq!(tri.bg_kind, None);
    }

    #[test]
    fn deletion_renders_right_underline_and_left_wedge() {
        let left = "a\nb\nD1\nD2\nc\nd\n";
        let right = "a\nb\nc\nd\n";
        let hunks = compute_hunks(left, right, DiffOptions::default());
        let frame = render_cell_connector_frame(&hunks, &CellConnectorSpec::new(1, 1, 8, 3));
        assert!(frame.solved_cleanly);
        // Row 1 (right line 2, origin): right wedge + core have Delete underline.
        assert_eq!(frame.cell(1, 4).unwrap().ul_kind, Some(HunkKind::Delete));
        assert_eq!(frame.cell(1, 2).unwrap().ul_kind, Some(HunkKind::Delete));
        // Row 2 (left line 3, first deleted row): left wedge carries ◤ in Delete color.
        let tri = frame.cell(2, 0).unwrap();
        assert_eq!(tri.glyph, '◤');
        assert_eq!(tri.fg_kind, Some(HunkKind::Delete));
        assert_eq!(tri.bg_kind, None);
    }

    #[test]
    fn change_renders_solid_corridor_and_transition_wedges_when_uneven() {
        let left = "a\nold1\nc\nd\n";
        let right = "a\nnew1\nnew2\nnew3\nc\nd\n";
        let hunks = compute_hunks(left, right, DiffOptions::default());
        let frame = render_cell_connector_frame(&hunks, &CellConnectorSpec::new(1, 1, 8, 3));
        assert!(frame.solved_cleanly);
        // Row 1 (overlap): full solid Change corridor across all 5 cols.
        for col in 0..5 {
            assert_eq!(frame.cell(1, col).unwrap().bg_kind, Some(HunkKind::Change));
        }
        // Row 2 (right extends below overlap): right wedge carries ◥ (from above overlap).
        let wedge = frame.cell(2, 4).unwrap();
        assert_eq!(wedge.glyph, '◥');
        assert_eq!(wedge.fg_kind, Some(HunkKind::Change));
    }

    #[test]
    fn scrolled_offset_routes_vertical_rail_and_flips_triangle_from_below() {
        let left = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
        let right = "1\n2\nA1\nA2\n3\n4\n5\n6\n7\n8\n9\n10\n";
        let hunks = compute_hunks(left, right, DiffOptions::default());

        // Case 1: Origin row (left line 2 -> screen row 1) sits INSIDE the visible add block
        // (right lines 3..=4 at screen rows 0..=1) -> same-row ◢ with underline at row 1.
        let frame_split = render_cell_connector_frame(&hunks, &CellConnectorSpec::new(1, 3, 10, 3));
        assert!(frame_split.solved_cleanly);
        let tri_split = frame_split.cell(1, 4).unwrap();
        assert_eq!(tri_split.glyph, '◢');
        assert_eq!(tri_split.fg_kind, Some(HunkKind::Add));
        assert_eq!(tri_split.ul_kind, Some(HunkKind::Add));

        // Case 2: Entire visible add block (A2 at screen row 0) sits STRICTLY ABOVE
        // origin row (left line 2 -> screen row 1) -> from-below ◢ with underline at row 0 + vertical rail.
        let frame_below = render_cell_connector_frame(&hunks, &CellConnectorSpec::new(1, 4, 10, 3));
        assert!(frame_below.solved_cleanly);
        let tri_below = frame_below.cell(0, 4).unwrap();
        assert_eq!(tri_below.glyph, '◢');
        assert_eq!(tri_below.fg_kind, Some(HunkKind::Add));
        assert_eq!(tri_below.ul_kind, Some(HunkKind::Add));
        assert!(frame_below.cells.iter().any(|c| c.glyph == '│'));
    }

    #[test]
    fn dense_overlapping_routes_never_collide_on_adjacent_columns() {
        let mut left = String::new();
        let mut right = String::new();
        for i in 1..=30 {
            left.push_str(&format!("line {i}\n"));
            if i % 3 == 1 {
                right.push_str(&format!("line {i}\nadded_{i}_a\nadded_{i}_b\n"));
            } else if i % 3 == 2 {
                // deleted
            } else {
                right.push_str(&format!("changed_{i}\n"));
            }
        }
        let hunks = compute_hunks(&left, &right, DiffOptions::default());
        let base = build_base_paths(&hunks);
        let core_w = pressure_core_width(&base, 3, 20, Some(25));
        assert!((5..=20).contains(&core_w));

        // Independently scroll panes apart to create dense parallel vertical rails.
        let spec = CellConnectorSpec {
            left_topline: 2,
            right_topline: 9,
            rows: 24,
            core_width: core_w,
            active_chunk: Some(3),
            mirror_sides: false,
            mirror_colors: false,
            wedge_style: WedgeStyle::Unicode,
            max_visible_routes: MAX_VISIBLE_CONNECTOR_ROUTES,
        };
        let projected = project_for_toplines(&base, spec.left_topline, spec.right_topline, spec.rows, spec.rows);
        let plan = solve_with_cascade(&projected, &spec);

        // Verify zero unrelated segments occupy same or adjacent columns on any row.
        let mut occupied: HashMap<(isize, usize), usize> = HashMap::new();
        for (ri, r) in plan.routes.iter().enumerate() {
            assert!(
                !route_collides(&plan.routes, ri, &r.segments, &occupied),
                "collision detected for route {ri} (chunk {})",
                r.chunk
            );
            reserve_segments(&r.segments, &mut occupied, ri, None);
        }

        // Frame renders cleanly with vertical rails visible.
        let frame = render_cell_connector_from_paths(&base, &spec);
        assert!(frame.cells.iter().any(|c| c.glyph == '│'));
    }

    #[test]
    fn mirror_colors_and_cell_fill_wedges_map_correctly() {
        let left = "a\nb\nc\n";
        let right = "a\nb\nX\nc\n";
        let hunks = compute_hunks(left, right, DiffOptions::default());
        let mut spec = CellConnectorSpec::new(1, 1, 6, 3);
        spec.mirror_colors = true;
        spec.wedge_style = WedgeStyle::CellFill;
        let frame = render_cell_connector_frame(&hunks, &spec);
        let tri = frame.cell(2, 4).unwrap();
        // Powerline upper-right cell-fill wedge for ◥ is U+E0BE, color mirrored Add -> Delete.
        assert_eq!(tri.glyph, '\u{E0BE}');
        assert_eq!(tri.fg_kind, Some(HunkKind::Delete));
    }
}
