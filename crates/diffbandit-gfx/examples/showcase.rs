//! Live Kitty Graphics Protocol visual showcase for `diffbandit-diff` + `diffbandit-gfx`.
//!
//! Renders a real multi-hunk side-by-side diff with:
//! - Anti-aliased cubic bezier connector ribbons (Kitty Graphics + Unicode placeholders)
//! - Pixel-resolution left & right overview minimaps (translucent viewport thumb + semantic bars)
//! - Intra-line word emphasis spans & active-hunk borders
//! - Automatic tmux DCS passthrough (`$TMUX`) & Ghostty macOS Display P3 color conversion
//!
//! Usage:
//!   cargo run --release -p diffbandit-gfx --example showcase
//!   cargo run --release -p diffbandit-gfx --example showcase -- --scroll-right 3 --active 2
//!   cargo run --release -p diffbandit-gfx --example showcase -- --png /tmp/diffbandit-preview

use std::io::{self, Write};
use std::process::Command;
use std::time::Instant;

use diffbandit_diff::{compute_hunks, DiffOptions, Hunk, HunkKind};
use diffbandit_gfx::kitty::{self, TransmitOptions};
use diffbandit_gfx::{
    detect_image_colorspace, kitty_core_cols, kitty_divider_px, marks_from_hunks, render_minimap,
    render_ribbons, ribbons_from_hunks, zlib, CellSize, ColorspacePreference, ImageColorspace,
    InsertionLineSpec, MinimapPalette, MinimapSide, MinimapSpec, RenderSpec, Rgb, RibbonPalette,
    TerminalEnv, Viewport, KITTY_DIVIDER_LINES,
};

const LEFT_SAMPLE: &str = "\
use std::collections::HashMap;

pub struct DiffEngine {
    ignore_whitespace: bool,
    max_edits: usize,
}

impl DiffEngine {
    pub fn new(ignore_whitespace: bool) -> Self {
        Self {
            ignore_whitespace,
            max_edits: 20_000,
        }
    }

    pub fn legacy_tokenize(&self, input: &str) -> Vec<String> {
        input
            .split_whitespace()
            .map(ToOwned::to_owned)
            .collect()
    }

    pub fn compare(&self, left: &[&str], right: &[&str]) -> Vec<(usize, usize)> {
        let mut pairs = Vec::new();
        for (i, line) in left.iter().enumerate() {
            if right.get(i) != Some(line) {
                pairs.push((i, i));
            }
        }
        pairs
    }
}
";

const RIGHT_SAMPLE: &str = "\
use std::collections::BTreeMap;

/// IntelliJ-aligned diff and merge engine.
pub struct DiffEngine {
    ignore_whitespace: bool,
    smart_align: bool,
    max_edits: usize,
}

impl DiffEngine {
    pub fn new(ignore_whitespace: bool) -> Self {
        Self {
            ignore_whitespace,
            smart_align: true,
            max_edits: 20_000,
        }
    }

    pub fn compare_lines(
        &self,
        left: &[&str],
        right: &[&str],
    ) -> BTreeMap<usize, (usize, usize)> {
        let mut hunks = BTreeMap::new();
        for (i, line) in left.iter().enumerate() {
            if right.get(i) != Some(line) {
                hunks.insert(i, (i, i + 1));
            }
        }
        hunks
    }

    pub fn resolve_simple(&self, base: &str, local: &str, remote: &str) -> Option<String> {
        let _ = (base, local, remote);
        None
    }
}
";

struct Args {
    scroll_left: usize,
    scroll_right: usize,
    active_chunk: usize,
    rows: usize,
    pane_width: usize,
    cell: Option<CellSize>,
    png_dir: Option<String>,
    force_p3: Option<ColorspacePreference>,
}

fn parse_args() -> Args {
    let mut args = Args {
        scroll_left: 1,
        scroll_right: 1,
        active_chunk: 4,
        rows: 26,
        pane_width: 44,
        cell: None,
        png_dir: None,
        force_p3: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--scroll-left" => {
                if let Some(v) = it.next() {
                    args.scroll_left = v.parse().unwrap_or(1).max(1);
                }
            }
            "--scroll-right" => {
                if let Some(v) = it.next() {
                    args.scroll_right = v.parse().unwrap_or(1).max(1);
                }
            }
            "--active" => {
                if let Some(v) = it.next() {
                    args.active_chunk = v.parse().unwrap_or(1);
                }
            }
            "--rows" => {
                if let Some(v) = it.next() {
                    args.rows = v.parse().unwrap_or(26).clamp(8, 80);
                }
            }
            "--width" => {
                if let Some(v) = it.next() {
                    args.pane_width = v.parse().unwrap_or(44).clamp(24, 90);
                }
            }
            "--cell-px" => {
                if let Some(v) = it.next() {
                    if let Some((w, h)) = v.split_once('x') {
                        if let (Ok(cw), Ok(ch)) = (w.parse(), h.parse()) {
                            args.cell = Some(CellSize::new(cw, ch));
                        }
                    }
                }
            }
            "--png" => {
                args.png_dir = it.next();
            }
            "--p3" => args.force_p3 = Some(ColorspacePreference::DisplayP3),
            "--srgb" => args.force_p3 = Some(ColorspacePreference::Srgb),
            _ => {}
        }
    }
    args
}

fn detect_tmux_cell() -> (bool, Option<String>, Option<CellSize>) {
    if std::env::var_os("TMUX").is_none() {
        return (false, None, None);
    }
    let out = Command::new("tmux")
        .args([
            "display-message",
            "-p",
            "#{client_termtype}\t#{client_cell_width}\t#{client_cell_height}",
        ])
        .output();
    let Ok(out) = out else {
        return (true, None, None);
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut parts = text.trim().split('\t');
    let term = parts.next().map(String::from);
    let cw = parts.next().and_then(|s| s.parse::<u32>().ok());
    let ch = parts.next().and_then(|s| s.parse::<u32>().ok());
    let cell = match (cw, ch) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some(CellSize::new(w, h)),
        _ => None,
    };
    (true, term, cell)
}

fn bg_sgr(c: Rgb) -> String {
    format!("\x1b[48;2;{};{};{}m", c.r, c.g, c.b)
}

fn fg_sgr(c: Rgb) -> String {
    format!("\x1b[38;2;{};{};{}m", c.r, c.g, c.b)
}

fn ul_sgr(c: Rgb) -> String {
    format!("\x1b[4;58;2;{};{};{}m", c.r, c.g, c.b)
}

fn line_hunk_info(hunks: &[Hunk], line_1based: usize, is_left: bool) -> (Option<&Hunk>, Option<HunkKind>) {
    let mut inside = None;
    let mut anchor_ul = None;
    for h in hunks {
        let side = if is_left { h.left } else { h.right };
        if side.count > 0 && line_1based >= side.start && line_1based < side.start + side.count {
            inside = Some(h);
        } else if side.count == 0 && side.start == line_1based {
            anchor_ul = Some(h.kind);
        }
    }
    (inside, anchor_ul)
}

fn render_code_cell(
    line: &str,
    width: usize,
    hunk: Option<&Hunk>,
    line_num: usize,
    is_left: bool,
    anchor_ul: Option<HunkKind>,
    palette: RibbonPalette,
) -> String {
    let base_bg = Rgb::from_hex(0x1e1e2e);
    let text_fg = Rgb::from_hex(0xcdd6f4);
    let emph_add = Rgb::from_hex(0x416e58);
    let emph_del = Rgb::from_hex(0x753c4d);
    let emph_chg = Rgb::from_hex(0x3f5b8a);

    let band_bg = match hunk {
        Some(h) => match h.kind {
            HunkKind::Add => palette.add.fill,
            HunkKind::Delete => palette.delete.fill,
            HunkKind::Change => palette.change.fill,
        },
        None => base_bg,
    };

    let ul_color = anchor_ul.map(|k| match k {
        HunkKind::Add => palette.add.insertion.unwrap_or(palette.add.fill),
        HunkKind::Delete => palette.delete.insertion.unwrap_or(palette.delete.fill),
        HunkKind::Change => palette.change.fill,
    });

    // Collect 1-based inclusive intra-line spans if present.
    let spans: Vec<(usize, usize, Rgb)> = match hunk.and_then(|h| h.inner_spans.as_ref()) {
        Some(inner) => {
            let mut v = Vec::new();
            let list = if is_left {
                inner.left.get(&line_num)
            } else {
                inner.right.get(&line_num)
            };
            if let Some(ls) = list {
                let c = if is_left { emph_del } else { emph_chg };
                for sp in ls {
                    v.push((sp.start, sp.end, c));
                }
            }
            if !is_left {
                if let Some(&col) = inner.add_start.get(&line_num) {
                    v.push((col, line.len().max(col), emph_add));
                }
            }
            v
        }
        None => Vec::new(),
    };

    let mut out = String::with_capacity(width * 2 + 32);
    out.push_str(&fg_sgr(text_fg));
    if let Some(uc) = ul_color {
        out.push_str(&ul_sgr(uc));
    }

    let bytes = line.as_bytes();
    let mut rendered_cols = 0usize;
    let mut byte_idx = 0usize;
    for ch in line.chars() {
        if rendered_cols >= width {
            break;
        }
        let col1 = byte_idx + 1;
        let bg = spans
            .iter()
            .find(|&&(s, e, _)| col1 >= s && col1 <= e)
            .map_or(band_bg, |&(_, _, c)| c);
        out.push_str(&bg_sgr(bg));
        out.push(ch);
        rendered_cols += 1;
        byte_idx += ch.len_utf8();
        let _ = bytes;
    }

    out.push_str(&bg_sgr(band_bg));
    for _ in rendered_cols..width {
        out.push(' ');
    }
    out.push_str("\x1b[0m");
    out
}

fn main() -> io::Result<()> {
    let args = parse_args();
    let (in_tmux, outer_term, tmux_cell) = detect_tmux_cell();
    let cell = args.cell.or(tmux_cell).unwrap_or(CellSize::HIDPI_ESTIMATE);
    let env = TerminalEnv::from_process(outer_term.as_deref());
    let colorspace = detect_image_colorspace(args.force_p3.unwrap_or(ColorspacePreference::Auto), env);

    let t0 = Instant::now();
    let hunks = compute_hunks(LEFT_SAMPLE, RIGHT_SAMPLE, DiffOptions::default());
    let diff_us = t0.elapsed().as_micros();

    let left_lines: Vec<&str> = LEFT_SAMPLE.lines().collect();
    let right_lines: Vec<&str> = RIGHT_SAMPLE.lines().collect();
    let active_chunk = if hunks.is_empty() {
        None
    } else if args.active_chunk == 0 || args.active_chunk > hunks.len() {
        Some(hunks.len().clamp(1, 4))
    } else {
        Some(args.active_chunk)
    };

    let view = Viewport {
        left_topline: args.scroll_left as f64,
        right_topline: args.scroll_right as f64,
        rows: args.rows,
        active_chunk,
        mirror: false,
    };
    let ribbons = ribbons_from_hunks(&hunks, view);

    // Core curve cols + 2 edge columns (matching IntelliJ's flat-to-curve divider).
    let core_cols = kitty_core_cols(KITTY_DIVIDER_LINES, cell).max(3) as u32;
    let gutter_cols = core_cols + 2;
    let curve_w = kitty_divider_px(KITTY_DIVIDER_LINES, cell);

    let srgb_palette = RibbonPalette::dark_default();
    let img_palette = srgb_palette.convert(colorspace);
    let mut rspec = RenderSpec::new(gutter_cols, args.rows as u32, cell, img_palette);
    rspec.curve_w = Some(curve_w);
    rspec.insertion_line = InsertionLineSpec {
        thickness: 1.0 / 14.0,
        offset: 1.0 / 18.0,
    };

    let t_gfx = Instant::now();
    let ribbon_img = render_ribbons(&ribbons, &rspec);

    let mm_palette = MinimapPalette::dark_default().convert(colorspace);
    let left_marks = marks_from_hunks(&hunks, MinimapSide::Left, active_chunk);
    let right_marks = marks_from_hunks(&hunks, MinimapSide::Right, active_chunk);
    let left_mm_img = render_minimap(
        &left_marks,
        &MinimapSpec {
            cols: 1,
            rows: args.rows as u32,
            cell,
            total_lines: left_lines.len(),
            viewport_top: args.scroll_left as f64,
            viewport_lines: args.rows as f64,
            cursor_line: active_chunk
                .and_then(|i| hunks.get(i - 1))
                .map(|h| h.left.start.max(1)),
            palette: mm_palette,
        },
    );
    let right_mm_img = render_minimap(
        &right_marks,
        &MinimapSpec {
            cols: 1,
            rows: args.rows as u32,
            cell,
            total_lines: right_lines.len(),
            viewport_top: args.scroll_right as f64,
            viewport_lines: args.rows as f64,
            cursor_line: active_chunk
                .and_then(|i| hunks.get(i - 1))
                .map(|h| h.right.start.max(1)),
            palette: mm_palette,
        },
    );
    let raster_us = t_gfx.elapsed().as_micros();

    // Optional PNG export for visual inspection outside a Kitty terminal.
    if let Some(ref dir) = args.png_dir {
        std::fs::create_dir_all(dir)?;
        std::fs::write(format!("{dir}/ribbons.png"), zlib::encode_png(&ribbon_img))?;
        std::fs::write(format!("{dir}/minimap_left.png"), zlib::encode_png(&left_mm_img))?;
        std::fs::write(format!("{dir}/minimap_right.png"), zlib::encode_png(&right_mm_img))?;
        eprintln!("Wrote PNGs to {dir}/{{ribbons,minimap_left,minimap_right}}.png");
    }

    let t_z = Instant::now();
    let rib_z = zlib::compress_zlib(&ribbon_img.pixels);
    let lmm_z = zlib::compress_zlib(&left_mm_img.pixels);
    let rmm_z = zlib::compress_zlib(&right_mm_img.pixels);
    let zlib_us = t_z.elapsed().as_micros();

    // Fixed non-colliding image IDs for this showcase.
    const ID_RIBBONS: u32 = 0x0044_4201;
    const ID_MM_LEFT: u32 = 0x0044_4202;
    const ID_MM_RIGHT: u32 = 0x0044_4203;

    let transmit = |id: u32, w: u32, h: u32, cols: u32, rows: u32, payload: &[u8]| -> String {
        let chunks = kitty::transmit_virtual(&TransmitOptions::direct(id, w, h, cols, rows, payload, true));
        if in_tmux {
            kitty::wrap_tmux_all(&chunks)
        } else {
            chunks.concat()
        }
    };

    let mut out = String::with_capacity(16_384);
    out.push_str(kitty::SYNC_START);
    out.push_str(&transmit(ID_RIBBONS, ribbon_img.width, ribbon_img.height, gutter_cols, args.rows as u32, &rib_z));
    out.push_str(&transmit(ID_MM_LEFT, left_mm_img.width, left_mm_img.height, 1, args.rows as u32, &lmm_z));
    out.push_str(&transmit(ID_MM_RIGHT, right_mm_img.width, right_mm_img.height, 1, args.rows as u32, &rmm_z));

    let hdr_bg = bg_sgr(Rgb::from_hex(0x181825));
    let hdr_fg = fg_sgr(Rgb::from_hex(0xbac2de));
    let num_fg = fg_sgr(Rgb::from_hex(0x6c7086));
    let base_bg = Rgb::from_hex(0x1e1e2e);

    let left_hdr = format!(" {:<width$}", "OLD  src/engine.rs", width = args.pane_width + 3);
    let mid_hdr = format!("{:^width$}", "≈", width = gutter_cols as usize);
    let right_hdr = format!(" {:<width$}", "NEW  src/engine.rs", width = args.pane_width + 3);
    out.push_str(&format!(
        "{hdr_bg}{hdr_fg} {left_hdr}{mid_hdr}{right_hdr} \x1b[0m\n"
    ));

    let rib_fg = kitty::id_fg_sgr(ID_RIBBONS);
    let lmm_fg = kitty::id_fg_sgr(ID_MM_LEFT);
    let rmm_fg = kitty::id_fg_sgr(ID_MM_RIGHT);

    for row in 0..args.rows {
        let l_num = args.scroll_left + row;
        let r_num = args.scroll_right + row;
        let l_line = left_lines.get(l_num - 1).copied();
        let r_line = right_lines.get(r_num - 1).copied();

        let (l_hunk, l_ul) = if l_line.is_some() {
            line_hunk_info(&hunks, l_num, true)
        } else {
            (None, None)
        };
        let (r_hunk, r_ul) = if r_line.is_some() {
            line_hunk_info(&hunks, r_num, false)
        } else {
            (None, None)
        };

        let l_num_bg = match l_hunk {
            Some(h) => match h.kind {
                HunkKind::Add => srgb_palette.add.fill,
                HunkKind::Delete => srgb_palette.delete.fill,
                HunkKind::Change => srgb_palette.change.fill,
            },
            None => base_bg,
        };
        let r_num_bg = match r_hunk {
            Some(h) => match h.kind {
                HunkKind::Add => srgb_palette.add.fill,
                HunkKind::Delete => srgb_palette.delete.fill,
                HunkKind::Change => srgb_palette.change.fill,
            },
            None => base_bg,
        };

        // 1. Left pixel minimap (1 cell Kitty placeholder)
        out.push_str(&bg_sgr(base_bg));
        out.push_str(&lmm_fg);
        out.push_str(&kitty::placeholder(row, 0).unwrap_or_else(|| " ".to_string()));
        out.push_str("\x1b[0m");

        // 2. Left code pane + left line number
        out.push_str(&render_code_cell(
            l_line.unwrap_or(""),
            args.pane_width,
            l_hunk,
            l_num,
            true,
            l_ul,
            srgb_palette,
        ));
        let l_num_str = l_line.map_or_else(|| "   ".to_string(), |_| format!("{l_num:>3}"));
        out.push_str(&bg_sgr(l_num_bg));
        out.push_str(&num_fg);
        if let Some(k) = l_ul {
            let uc = match k {
                HunkKind::Add => srgb_palette.add.insertion.unwrap_or(srgb_palette.add.fill),
                HunkKind::Delete => srgb_palette.delete.insertion.unwrap_or(srgb_palette.delete.fill),
                HunkKind::Change => srgb_palette.change.fill,
            };
            out.push_str(&ul_sgr(uc));
        }
        out.push_str(&format!("{l_num_str} "));
        out.push_str("\x1b[0m");

        // 3. Center bezier ribbon gutter (Kitty placeholder run)
        out.push_str(&bg_sgr(base_bg));
        out.push_str(&rib_fg);
        out.push_str(
            &kitty::placeholder_run(row, 0, gutter_cols as usize)
                .unwrap_or_else(|| " ".repeat(gutter_cols as usize)),
        );
        out.push_str("\x1b[0m");

        // 4. Right line number + right code pane
        let r_num_str = r_line.map_or_else(|| "   ".to_string(), |_| format!("{r_num:>3}"));
        out.push_str(&bg_sgr(r_num_bg));
        out.push_str(&num_fg);
        if let Some(k) = r_ul {
            let uc = match k {
                HunkKind::Add => srgb_palette.add.insertion.unwrap_or(srgb_palette.add.fill),
                HunkKind::Delete => srgb_palette.delete.insertion.unwrap_or(srgb_palette.delete.fill),
                HunkKind::Change => srgb_palette.change.fill,
            };
            out.push_str(&ul_sgr(uc));
        }
        out.push_str(&format!(" {r_num_str}"));
        out.push_str("\x1b[0m");
        out.push_str(&render_code_cell(
            r_line.unwrap_or(""),
            args.pane_width,
            r_hunk,
            r_num,
            false,
            r_ul,
            srgb_palette,
        ));

        // 5. Right pixel minimap (1 cell Kitty placeholder)
        out.push_str(&bg_sgr(base_bg));
        out.push_str(&rmm_fg);
        out.push_str(&kitty::placeholder(row, 0).unwrap_or_else(|| " ".to_string()));
        out.push_str("\x1b[0m\n");
    }

    let cs_name = match colorspace {
        ImageColorspace::Srgb => "sRGB",
        ImageColorspace::DisplayP3 => "Display P3",
    };
    let raw_bytes = ribbon_img.pixels.len() + left_mm_img.pixels.len() + right_mm_img.pixels.len();
    let z_bytes = rib_z.len() + lmm_z.len() + rmm_z.len();
    out.push_str(&format!(
        "{hdr_bg}{hdr_fg} diffbandit-gfx | {} hunks | diff {diff_us}µs | raster {raster_us}µs | zlib {zlib_us}µs ({:.1}x) | {cs_name} | cell {}x{} | tmux={} \x1b[0m\n",
        hunks.len(),
        raw_bytes as f64 / z_bytes.max(1) as f64,
        cell.w,
        cell.h,
        in_tmux,
    ));
    out.push_str(kitty::SYNC_END);

    let mut stdout = io::stdout().lock();
    stdout.write_all(out.as_bytes())?;
    stdout.flush()?;
    Ok(())
}
