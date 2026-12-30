//! Anti-aliased Kitty Graphics cubic-bezier commit graph (DAG) layout and
//! pixel rasterizer, plus Unicode cell fallback.
//!
//! Renders branch lanes, smooth S-curve forks and merges with C1 vertical
//! tangents, and crisp circular commit nodes (HEAD ring, merge double-ring,
//! regular filled dot) with dark halo cutouts so edges never clutter nodes.

use crate::color::{srgb_to_display_p3, ImageColorspace, Rgb};
use crate::curves::CellSize;
use crate::raster::RgbaImage;

/// Minimal commit topology input for DAG lane layout.
#[derive(Debug, Clone)]
pub struct GraphCommit {
    pub hash: String,
    pub parents: Vec<String>,
    pub is_head: bool,
}

/// Computed lane routing for one row of the commit graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphRow {
    pub lane: usize,
    pub color: usize,
    pub is_head: bool,
    pub is_merge: bool,
    /// Vertical rails passing uninterrupted from top to bottom of this row: `(lane, color)`.
    pub pass_through: Vec<(usize, usize)>,
    /// True if `self.lane` enters from the top of this row into the commit node.
    pub top_to_node_self: bool,
    /// True if `self.lane` continues straight down from the commit node to the bottom.
    pub node_to_bot_self: bool,
    /// Converging edges entering from top of another lane into `(self.lane, mid)`: `(from_lane, color)`.
    pub top_to_node: Vec<(usize, usize)>,
    /// Diverging/merge edges leaving `(self.lane, mid)` to bottom of another lane: `(to_lane, color)`.
    pub node_to_bot: Vec<(usize, usize)>,
    /// Number of active lanes spanning this row (for width estimation).
    pub width_lanes: usize,
}

/// Complete computed DAG layout for a commit list.
#[derive(Debug, Clone, Default)]
pub struct GraphLayout {
    pub rows: Vec<GraphRow>,
    pub max_lanes: usize,
}

#[derive(Debug, Clone)]
struct ActiveLane {
    expected_hash: String,
    color: usize,
}

/// Compute topological lane routing for commits ordered newest -> oldest
/// (`git log --all --topo-order`).
pub fn compute_graph_layout(commits: &[GraphCommit]) -> GraphLayout {
    let mut lanes: Vec<Option<ActiveLane>> = Vec::new();
    let mut next_color: usize = 0;
    let mut rows = Vec::with_capacity(commits.len());
    let mut max_lanes = 1usize;

    let alloc_lane = |lanes: &mut Vec<Option<ActiveLane>>, hash: String, color: usize| -> usize {
        if let Some(pos) = lanes.iter().position(|l| l.is_none()) {
            lanes[pos] = Some(ActiveLane {
                expected_hash: hash,
                color,
            });
            pos
        } else {
            lanes.push(Some(ActiveLane {
                expected_hash: hash,
                color,
            }));
            lanes.len() - 1
        }
    };

    for commit in commits {
        // Find all active lanes currently expecting `commit.hash`.
        let matching: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                slot.as_ref()
                    .is_some_and(|al| al.expected_hash == commit.hash)
                    .then_some(i)
            })
            .collect();

        let (node_lane, node_color, top_to_node_self) = if let Some(&first) = matching.first() {
            let color = lanes[first].as_ref().map(|l| l.color).unwrap_or(0);
            (first, color, true)
        } else {
            let color = next_color;
            next_color += 1;
            let pos = if let Some(free) = lanes.iter().position(|l| l.is_none()) {
                free
            } else {
                lanes.push(None);
                lanes.len() - 1
            };
            (pos, color, false)
        };

        // Any secondary lanes expecting `commit.hash` converge smoothly into `node_lane`.
        let mut top_to_node = Vec::new();
        for &other in matching.iter().skip(1) {
            if let Some(al) = lanes[other].take() {
                top_to_node.push((other, al.color));
            }
        }

        // All other occupied lanes pass straight through top -> bottom.
        let mut pass_through = Vec::new();
        for (i, slot) in lanes.iter().enumerate() {
            if i == node_lane {
                continue;
            }
            if let Some(al) = slot {
                pass_through.push((i, al.color));
            }
        }

        // Free `node_lane` before assigning outgoing parent edges.
        if node_lane < lanes.len() {
            lanes[node_lane] = None;
        }

        let mut node_to_bot_self = false;
        let mut node_to_bot = Vec::new();
        let is_merge = commit.parents.len() > 1;

        for (p_idx, parent_hash) in commit.parents.iter().enumerate() {
            // Check if another active lane already expects this parent.
            let existing_lane = lanes.iter().position(|slot| {
                slot.as_ref()
                    .is_some_and(|al| al.expected_hash == *parent_hash)
            });

            if p_idx == 0 {
                // Keep mainline/leftmost lanes straight: if `parent_hash` is already
                // expected in a *leftward* lane (`existing < node_lane`), curve this
                // side-branch left into it and free `node_lane`. Otherwise continue
                // straight down in `node_lane` so rightward side-branches converge
                // smoothly into `node_lane` on the parent's row!
                if let Some(el) = existing_lane.filter(|&el| el < node_lane) {
                    node_to_bot.push((el, node_color));
                } else {
                    lanes[node_lane] = Some(ActiveLane {
                        expected_hash: parent_hash.clone(),
                        color: node_color,
                    });
                    node_to_bot_self = true;
                }
            } else if let Some(el) = existing_lane {
                let edge_color = lanes[el]
                    .as_ref()
                    .map(|al| al.color)
                    .unwrap_or(node_color);
                if el == node_lane {
                    node_to_bot_self = true;
                } else {
                    node_to_bot.push((el, edge_color));
                }
            } else {
                // Secondary parent (merge) spawns a new branch lane with a fresh color!
                let branch_color = next_color;
                next_color += 1;
                let target_lane = alloc_lane(&mut lanes, parent_hash.clone(), branch_color);
                node_to_bot.push((target_lane, branch_color));
            }
        }

        // Trim trailing empty lanes so graph width stays compact.
        while lanes.last().is_some_and(|l| l.is_none()) {
            lanes.pop();
        }

        let mut row_max = node_lane + 1;
        for &(l, _) in &pass_through {
            row_max = row_max.max(l + 1);
        }
        for &(l, _) in &top_to_node {
            row_max = row_max.max(l + 1);
        }
        for &(l, _) in &node_to_bot {
            row_max = row_max.max(l + 1);
        }
        max_lanes = max_lanes.max(row_max);

        rows.push(GraphRow {
            lane: node_lane,
            color: node_color,
            is_head: commit.is_head,
            is_merge,
            pass_through,
            top_to_node_self,
            node_to_bot_self,
            top_to_node,
            node_to_bot,
            width_lanes: row_max,
        });
    }

    GraphLayout { rows, max_lanes }
}

/// Color palette for the Kitty Bezier Commit Graph.
#[derive(Debug, Clone, Copy)]
pub struct GraphPalette {
    pub bg: Rgb,
    pub selected_bg: Rgb,
    pub head_core: Rgb,
    pub lane_colors: [Rgb; 8],
}

impl GraphPalette {
    pub const fn dark_default() -> Self {
        Self {
            bg: Rgb::from_hex(0x1e1e2e),
            selected_bg: Rgb::from_hex(0x313244),
            head_core: Rgb::from_hex(0xf9e2af),
            lane_colors: [
                Rgb::from_hex(0x89b4fa), // Blue (main)
                Rgb::from_hex(0xa6e3a1), // Green
                Rgb::from_hex(0xcba6f7), // Mauve
                Rgb::from_hex(0xfab387), // Peach
                Rgb::from_hex(0x94e2d5), // Teal
                Rgb::from_hex(0xf38ba8), // Pink/Red
                Rgb::from_hex(0xf9e2af), // Yellow
                Rgb::from_hex(0x89dceb), // Sky
            ],
        }
    }

    pub const fn light_default() -> Self {
        Self {
            bg: Rgb::from_hex(0xffffff),
            selected_bg: Rgb::from_hex(0xddf4ff),
            head_core: Rgb::from_hex(0x9a6700),
            lane_colors: [
                Rgb::from_hex(0x0969da), // Blue (main)
                Rgb::from_hex(0x1a7f37), // Green
                Rgb::from_hex(0x8250df), // Purple
                Rgb::from_hex(0xbc4c00), // Orange
                Rgb::from_hex(0x0550ae), // Deep Blue
                Rgb::from_hex(0xcf222e), // Red
                Rgb::from_hex(0x9a6700), // Amber
                Rgb::from_hex(0x1b7c83), // Teal
            ],
        }
    }

    pub fn convert(self, cs: ImageColorspace) -> Self {
        let conv = |c: Rgb| match cs {
            ImageColorspace::DisplayP3 => srgb_to_display_p3(c),
            ImageColorspace::Srgb => c,
        };
        let mut lc = self.lane_colors;
        for c in &mut lc {
            *c = conv(*c);
        }
        Self {
            bg: conv(self.bg),
            selected_bg: conv(self.selected_bg),
            head_core: conv(self.head_core),
            lane_colors: lc,
        }
    }

    #[inline]
    pub fn lane_color(&self, idx: usize) -> Rgb {
        self.lane_colors[idx % self.lane_colors.len()]
    }
}

/// Parameters for rasterizing a visible commit-graph slice to RGBA pixels.
#[derive(Debug, Clone, Copy)]
pub struct GraphRenderSpec {
    pub cols: u32,
    pub rows: u32,
    pub cell: CellSize,
    pub max_lanes: usize,
    pub selected_row: Option<usize>, // 0-based visible row offset
    pub palette: GraphPalette,
}

#[inline]
fn blend_pixel(pixels: &mut [u8], width: u32, x: i32, y: i32, color: Rgb, alpha: f64) {
    if x < 0 || y < 0 || alpha <= 0.001 {
        return;
    }
    let ux = x as u32;
    let uy = y as u32;
    let idx = ((uy * width + ux) * 4) as usize;
    if idx + 3 >= pixels.len() {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let dst_a = pixels[idx + 3] as f64 / 255.0;
    let out_a = a + dst_a * (1.0 - a);
    if out_a <= 1e-6 {
        return;
    }
    let mix_ch = |src: u8, dst: u8| -> u8 {
        let v = (src as f64 * a + dst as f64 * dst_a * (1.0 - a)) / out_a;
        v.round().clamp(0.0, 255.0) as u8
    };
    pixels[idx] = mix_ch(color.r, pixels[idx]);
    pixels[idx + 1] = mix_ch(color.g, pixels[idx + 1]);
    pixels[idx + 2] = mix_ch(color.b, pixels[idx + 2]);
    pixels[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Paint an anti-aliased line segment `(x0,y0) -> (x1,y1)` with half-width `hw`.
#[allow(clippy::too_many_arguments)]
fn draw_aa_segment(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    hw: f64,
    color: Rgb,
) {
    let pad = hw + 1.5;
    let min_x = ((x0.min(x1) - pad).floor() as i32).max(0);
    let max_x = ((x0.max(x1) + pad).ceil() as i32).min(width as i32 - 1);
    let min_y = ((y0.min(y1) - pad).floor() as i32).max(0);
    let max_y = ((y0.max(y1) + pad).ceil() as i32).min(height as i32 - 1);

    let dx = x1 - x0;
    let dy = y1 - y0;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-9 {
        return;
    }

    for py in min_y..=max_y {
        let fy = py as f64 + 0.5;
        for px in min_x..=max_x {
            let fx = px as f64 + 0.5;
            let t = (((fx - x0) * dx + (fy - y0) * dy) / len_sq).clamp(0.0, 1.0);
            let cx = x0 + t * dx;
            let cy = y0 + t * dy;
            let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let cov = (hw + 0.65 - dist).clamp(0.0, 1.0);
            if cov > 0.001 {
                blend_pixel(pixels, width, px, py, color, cov);
            }
        }
    }
}

/// Paint a smooth C1-tangent cubic bezier S-curve from `(x0, y0)` to `(x1, y1)`.
///
/// Control points lie vertically along `x0` and `x1` so the curve joins straight
/// vertical branch rails seamlessly with zero kink.
#[allow(clippy::too_many_arguments)]
fn draw_aa_bezier(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    hw: f64,
    color: Rgb,
) {
    if (x1 - x0).abs() < 0.25 {
        draw_aa_segment(pixels, width, height, x0, y0, x1, y1, hw, color);
        return;
    }
    let dy = y1 - y0;
    let c1y = y0 + dy * 0.55;
    let c2y = y1 - dy * 0.55;

    // Sample the cubic bezier into a polyline and evaluate minimum distance per
    // pixel inside the tight bounding box (avoids alpha double-blending at joints!).
    const STEPS: usize = 16;
    let mut pts = [(0.0f64, 0.0f64); STEPS + 1];
    for (i, pt) in pts.iter_mut().enumerate() {
        let t = i as f64 / STEPS as f64;
        let u = 1.0 - t;
        let u2 = u * u;
        let t2 = t * t;
        let bx = (u2 * u + 3.0 * u2 * t) * x0 + (3.0 * u * t2 + t2 * t) * x1;
        let by = u2 * u * y0 + 3.0 * u2 * t * c1y + 3.0 * u * t2 * c2y + t2 * t * y1;
        *pt = (bx, by);
    }

    let pad = hw + 1.5;
    let min_x = ((x0.min(x1) - pad).floor() as i32).max(0);
    let max_x = ((x0.max(x1) + pad).ceil() as i32).min(width as i32 - 1);
    let min_y = ((y0.min(y1) - pad).floor() as i32).max(0);
    let max_y = ((y0.max(y1) + pad).ceil() as i32).min(height as i32 - 1);

    for py in min_y..=max_y {
        let fy = py as f64 + 0.5;
        for px in min_x..=max_x {
            let fx = px as f64 + 0.5;
            let mut best_sq = f64::INFINITY;
            for seg in pts.windows(2) {
                let (ax, ay) = seg[0];
                let (bx, by) = seg[1];
                let dx = bx - ax;
                let dy = by - ay;
                let lsq = dx * dx + dy * dy;
                let t = if lsq > 1e-9 {
                    (((fx - ax) * dx + (fy - ay) * dy) / lsq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = ax + t * dx;
                let cy = ay + t * dy;
                let dsq = (fx - cx).powi(2) + (fy - cy).powi(2);
                if dsq < best_sq {
                    best_sq = dsq;
                }
            }
            let cov = (hw + 0.65 - best_sq.sqrt()).clamp(0.0, 1.0);
            if cov > 0.001 {
                blend_pixel(pixels, width, px, py, color, cov);
            }
        }
    }
}

/// Paint an anti-aliased filled disc centered at `(cx, cy)` with radius `r`.
#[allow(clippy::too_many_arguments)]
fn draw_aa_circle(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    cx: f64,
    cy: f64,
    radius: f64,
    color: Rgb,
    alpha_scale: f64,
) {
    let pad = radius + 1.5;
    let min_x = ((cx - pad).floor() as i32).max(0);
    let max_x = ((cx + pad).ceil() as i32).min(width as i32 - 1);
    let min_y = ((cy - pad).floor() as i32).max(0);
    let max_y = ((cy + pad).ceil() as i32).min(height as i32 - 1);

    for py in min_y..=max_y {
        let fy = py as f64 + 0.5;
        for px in min_x..=max_x {
            let fx = px as f64 + 0.5;
            let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let cov = (radius + 0.65 - dist).clamp(0.0, 1.0) * alpha_scale;
            if cov > 0.001 {
                blend_pixel(pixels, width, px, py, color, cov);
            }
        }
    }
}

/// Erase pixels inside an anti-aliased disc centered at `(cx, cy)` using
/// Porter-Duff destination-out so underlying cell backgrounds (including
/// transparent terminal backgrounds and selected-row highlights) show through.
fn clear_aa_circle(
    pixels: &mut [u8],
    width: u32,
    height: u32,
    cx: f64,
    cy: f64,
    radius: f64,
) {
    let pad = radius + 1.5;
    let min_x = ((cx - pad).floor() as i32).max(0);
    let max_x = ((cx + pad).ceil() as i32).min(width as i32 - 1);
    let min_y = ((cy - pad).floor() as i32).max(0);
    let max_y = ((cy + pad).ceil() as i32).min(height as i32 - 1);

    for py in min_y..=max_y {
        let fy = py as f64 + 0.5;
        for px in min_x..=max_x {
            let fx = px as f64 + 0.5;
            let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let cov = (radius + 0.65 - dist).clamp(0.0, 1.0);
            if cov > 0.001 {
                let idx = (((py as u32) * width + (px as u32)) * 4) as usize;
                if idx + 3 < pixels.len() {
                    let keep = 1.0 - cov;
                    let new_a = (pixels[idx + 3] as f64 * keep).round().clamp(0.0, 255.0) as u8;
                    pixels[idx + 3] = new_a;
                    if new_a == 0 {
                        pixels[idx] = 0;
                        pixels[idx + 1] = 0;
                        pixels[idx + 2] = 0;
                    }
                }
            }
        }
    }
}

/// Rasterize visible commit-graph rows into a transparent RGBA image ready for
/// Kitty Graphics transmission.
pub fn render_graph_rgba(rows: &[GraphRow], spec: &GraphRenderSpec) -> RgbaImage {
    let width = spec.cols.saturating_mul(spec.cell.w).max(1);
    let height = spec.rows.saturating_mul(spec.cell.h).max(1);
    let mut pixels = vec![0u8; (width * height * 4) as usize];

    if rows.is_empty() {
        return RgbaImage {
            width,
            height,
            pixels,
        };
    }

    let ch = spec.cell.h as f64;
    let lanes_fit = spec.max_lanes.max(1) as f64;
    let pad_x = (spec.cell.w as f64 * 0.4).min(6.0);
    let usable_w = (width as f64 - pad_x * 2.0).max(8.0);
    let lane_step = (usable_w / lanes_fit).min(spec.cell.w as f64 * 1.9).max(6.0);
    let lane_x = |lane: usize| -> f64 { pad_x + (lane as f64 + 0.5) * lane_step };

    let hw = (ch * 0.08).clamp(1.2, 2.6);
    let base_r = (ch * 0.21).min(lane_step * 0.36).clamp(3.0, 7.5);

    for (r_idx, row) in rows.iter().take(spec.rows as usize).enumerate() {
        let y_top = r_idx as f64 * ch;
        let y_mid = y_top + ch * 0.5;
        let y_bot = y_top + ch;
        let is_selected = spec.selected_row == Some(r_idx);

        // 1. Pass-through vertical rails.
        for &(lane, col_id) in &row.pass_through {
            let x = lane_x(lane);
            draw_aa_segment(
                &mut pixels,
                width,
                height,
                x,
                y_top,
                x,
                y_bot,
                hw,
                spec.palette.lane_color(col_id),
            );
        }

        // 2. Self vertical segments entering/leaving this node.
        let nx = lane_x(row.lane);
        let ncolor = spec.palette.lane_color(row.color);
        if row.top_to_node_self {
            draw_aa_segment(&mut pixels, width, height, nx, y_top, nx, y_mid, hw, ncolor);
        }
        if row.node_to_bot_self {
            draw_aa_segment(&mut pixels, width, height, nx, y_mid, nx, y_bot, hw, ncolor);
        }

        // 3. Converging bezier curves from top of other lanes into node.
        for &(from_lane, col_id) in &row.top_to_node {
            draw_aa_bezier(
                &mut pixels,
                width,
                height,
                lane_x(from_lane),
                y_top,
                nx,
                y_mid,
                hw,
                spec.palette.lane_color(col_id),
            );
        }

        // 4. Diverging / merge bezier curves from node down to other lanes.
        for &(to_lane, col_id) in &row.node_to_bot {
            draw_aa_bezier(
                &mut pixels,
                width,
                height,
                nx,
                y_mid,
                lane_x(to_lane),
                y_bot,
                hw,
                spec.palette.lane_color(col_id),
            );
        }

        // 5. Commit node on top with transparent alpha halo cutout so the
        //    cell background (opaque, selected, or transparent terminal) shows
        //    through cleanly without baking a hardcoded background color.
        let r = if is_selected { base_r * 1.18 } else { base_r };
        clear_aa_circle(&mut pixels, width, height, nx, y_mid, r + 1.8);
        draw_aa_circle(&mut pixels, width, height, nx, y_mid, r, ncolor, 1.0);
        if row.is_head {
            clear_aa_circle(&mut pixels, width, height, nx, y_mid, r * 0.56);
            draw_aa_circle(
                &mut pixels,
                width,
                height,
                nx,
                y_mid,
                r * 0.34,
                spec.palette.head_core,
                1.0,
            );
        } else if row.is_merge {
            clear_aa_circle(&mut pixels, width, height, nx, y_mid, r * 0.45);
        }
    }

    RgbaImage {
        width,
        height,
        pixels,
    }
}

/// Deterministic cache key for a visible graph slice.
pub fn graph_geometry_key(
    rows: &[GraphRow],
    cols: u32,
    vis_rows: u32,
    cell: CellSize,
    max_lanes: usize,
    selected_row: Option<usize>,
    colorspace: ImageColorspace,
) -> String {
    let mut key = format!(
        "g:{cols}x{vis_rows}@{}x{}:{max_lanes}:{selected_row:?}:{colorspace:?}|",
        cell.w, cell.h
    );
    for r in rows.iter().take(vis_rows as usize) {
        key.push_str(&format!(
            "{}:{}:{}{}",
            r.lane,
            r.color,
            u8::from(r.is_head),
            u8::from(r.is_merge)
        ));
        for &(l, c) in &r.pass_through {
            key.push_str(&format!("p{l}.{c}"));
        }
        for &(l, c) in &r.top_to_node {
            key.push_str(&format!("t{l}.{c}"));
        }
        for &(l, c) in &r.node_to_bot {
            key.push_str(&format!("b{l}.{c}"));
        }
        key.push(';');
    }
    key
}

/// Crisp Unicode box-drawing cell fallback for one commit-graph row (`cols` columns).
///
/// Uses a 4-way connectivity bitmask (`UP | DOWN | LEFT | RIGHT`) per cell so
/// converging/diverging branches connect seamlessly to the commit node with
/// continuous horizontal bars (`●─╮`, `●─┼─╯`, `◉─┤`) rather than disconnected
/// corner glyphs.
pub fn render_graph_cells(row: &GraphRow, cols: usize) -> Vec<(char, Option<usize>)> {
    const UP: u8 = 1;
    const DOWN: u8 = 2;
    const LEFT: u8 = 4;
    const RIGHT: u8 = 8;

    let mut masks = vec![0u8; cols];
    let mut colors: Vec<Option<usize>> = vec![None; cols];
    let lane_col = |lane: usize| lane * 2;
    let nc = lane_col(row.lane);

    // Pass-through vertical rails first so their color owns vertical/crossing cells.
    for &(l, c) in &row.pass_through {
        let col = lane_col(l);
        if col < cols {
            masks[col] |= UP | DOWN;
            colors[col] = Some(c);
        }
    }

    let mut connect_branch = |l: usize, c: usize, vert_bit: u8| {
        let lc = lane_col(l);
        if lc == nc {
            return;
        }
        let toward_node = if lc > nc { LEFT } else { RIGHT };
        if lc < cols {
            masks[lc] |= vert_bit | toward_node;
            if colors[lc].is_none() {
                colors[lc] = Some(c);
            }
        }
        let lo = nc.min(lc) + 1;
        let hi = nc.max(lc);
        for col in lo..hi {
            if col < cols {
                masks[col] |= LEFT | RIGHT;
                if colors[col].is_none() {
                    colors[col] = Some(c);
                }
            }
        }
    };

    for &(l, c) in &row.top_to_node {
        connect_branch(l, c, UP);
    }
    for &(l, c) in &row.node_to_bot {
        connect_branch(l, c, DOWN);
    }

    const VERT: u8 = UP | DOWN;
    const HORIZ: u8 = LEFT | RIGHT;
    const UP_LEFT: u8 = UP | LEFT;
    const UP_RIGHT: u8 = UP | RIGHT;
    const DOWN_LEFT: u8 = DOWN | LEFT;
    const DOWN_RIGHT: u8 = DOWN | RIGHT;
    const TEE_LEFT: u8 = UP | DOWN | LEFT;
    const TEE_RIGHT: u8 = UP | DOWN | RIGHT;
    const TEE_UP: u8 = UP | LEFT | RIGHT;
    const TEE_DOWN: u8 = DOWN | LEFT | RIGHT;
    const CROSS: u8 = UP | DOWN | LEFT | RIGHT;

    let mut cells: Vec<(char, Option<usize>)> = (0..cols)
        .map(|col| {
            let ch = match masks[col] {
                0 => ' ',
                VERT | UP | DOWN => '│',
                HORIZ | LEFT | RIGHT => '─',
                UP_LEFT => '╯',
                UP_RIGHT => '╰',
                DOWN_LEFT => '╮',
                DOWN_RIGHT => '╭',
                TEE_LEFT => '┤',
                TEE_RIGHT => '├',
                TEE_UP => '┴',
                TEE_DOWN => '┬',
                CROSS => '┼',
                _ => '─',
            };
            (ch, colors[col])
        })
        .collect();

    if nc < cols {
        let glyph = if row.is_head {
            '◉'
        } else if row.is_merge {
            '◎'
        } else {
            '●'
        };
        cells[nc] = (glyph, Some(row.color));
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dag_layout_routes_branch_and_merge_and_rasterizes_aa_pixels() {
        // Commit history (newest -> oldest):
        //   M (HEAD, merge of A and B)
        //   B (parent Base)
        //   A (parent Base)
        //   Base (root)
        let commits = vec![
            GraphCommit {
                hash: "M".into(),
                parents: vec!["A".into(), "B".into()],
                is_head: true,
            },
            GraphCommit {
                hash: "B".into(),
                parents: vec!["Base".into()],
                is_head: false,
            },
            GraphCommit {
                hash: "A".into(),
                parents: vec!["Base".into()],
                is_head: false,
            },
            GraphCommit {
                hash: "Base".into(),
                parents: vec![],
                is_head: false,
            },
        ];

        let layout = compute_graph_layout(&commits);
        assert_eq!(layout.rows.len(), 4);
        assert_eq!(layout.max_lanes, 2);
        // Merge row M sits in lane 0, sends second parent to lane 1.
        assert_eq!(layout.rows[0].lane, 0);
        assert!(layout.rows[0].is_head);
        assert!(layout.rows[0].is_merge);
        assert_eq!(layout.rows[0].node_to_bot.len(), 1);
        assert_eq!(layout.rows[0].node_to_bot[0].0, 1);
        // Row B sits in lane 1 while lane 0 passes through to A.
        assert_eq!(layout.rows[1].lane, 1);
        assert_eq!(layout.rows[1].pass_through.len(), 1);
        // Row Base converges lane 1 back into lane 0.
        assert_eq!(layout.rows[3].lane, 0);
        assert_eq!(layout.rows[3].top_to_node.len(), 1);

        let img = render_graph_rgba(
            &layout.rows,
            &GraphRenderSpec {
                cols: 6,
                rows: 4,
                cell: CellSize::new(10, 20),
                max_lanes: layout.max_lanes,
                selected_row: Some(0),
                palette: GraphPalette::dark_default(),
            },
        );
        assert_eq!(img.width, 60);
        assert_eq!(img.height, 80);
        let has_aa = img.pixels.chunks_exact(4).any(|p| p[3] > 0 && p[3] < 255);
        let has_opaque = img.pixels.chunks_exact(4).any(|p| p[3] == 255);
        assert!(has_aa && has_opaque);

        // Cell fallback emits connected box-drawing curves:
        //   row 0 (HEAD merge): `◉─╮`
        //   row 1 (lane 1):     `│ ●`
        //   row 3 (Base):       `●─╯`
        let row0: String = render_graph_cells(&layout.rows[0], 4)
            .into_iter()
            .map(|(ch, _)| ch)
            .collect();
        assert_eq!(row0, "◉─╮ ");
        let row1: String = render_graph_cells(&layout.rows[1], 4)
            .into_iter()
            .map(|(ch, _)| ch)
            .collect();
        assert_eq!(row1, "│ ● ");
        let row3: String = render_graph_cells(&layout.rows[3], 4)
            .into_iter()
            .map(|(ch, _)| ch)
            .collect();
        assert_eq!(row3, "●─╯ ");

        // Crossing a pass-through lane uses `┼` cleanly.
        let cross_row = GraphRow {
            lane: 0,
            color: 0,
            is_head: false,
            is_merge: true,
            top_to_node_self: true,
            node_to_bot_self: true,
            pass_through: vec![(1, 1)],
            top_to_node: vec![],
            node_to_bot: vec![(2, 2)],
            width_lanes: 3,
        };
        let cross_str: String = render_graph_cells(&cross_row, 6)
            .into_iter()
            .map(|(ch, _)| ch)
            .collect();
        assert_eq!(cross_str, "◎─┼─╮ ");
    }
}
