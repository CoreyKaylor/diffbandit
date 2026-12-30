//! Native Rust ANSI + Kitty Graphics pager (`diffbandit pager` & `diffbandit ext-diff`).
//!
//! Thin output adapter for Lazygit (`git.diffRenderers`), `git diff | diffbandit pager`,
//! and `GIT_EXTERNAL_DIFF` that reuses 100% of DiffBandit's core engines:
//! - `diffbandit_diff`: Myers/patience diff, word emphasis, folding, moved blocks,
//!   structured/lockfile Smart Diff, and unified diff parsing
//! - `diffbandit_gfx`: Kitty Bezier ribbons (`curves` + `raster` + `kitty` + `zlib`),
//!   Unicode cell connector (`cell_connector`), and visual image diff (`image_diff`)
//! - `crate::syntax` & `crate::theme`: multi-line syntax highlighting and automatic
//!   `diffbandit.nvim` cached colorscheme sync (`pager-theme-<dark|light>.json`)
//!
//! Emits strictly `gocui`-safe 24-bit SGR escapes (`0`/`1`/`3`/`4`/`38;2`/`48;2`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as FmtWrite;
use std::fs::OpenOptions;
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;

use diffbandit_diff::fold::{compute_fold_pairs, FoldOptions};
use diffbandit_diff::{
    changed_spans, compute_hunks_from_lines, detect_moved_blocks, detect_structured_format,
    parse_unified_diff, project_structured, DiffOptions, EolFlags, Hunk, HunkKind, HunkSide,
    InnerSpans, LineSpan, MoveOptions, MovedBlock, UnifiedBlock, UnifiedFile, UnifiedFileStatus,
};
use diffbandit_gfx::{
    analyze_image_diff, build_base_paths, compose_image_diff_kitty, decode_image_bytes,
    detect_format_bytes, detect_image_colorspace, is_image_path, kitty, kitty_divider_px,
    pressure_core_width, render_cell_connector_from_paths, render_ribbons,
    ribbons_from_hunks_and_moves, zlib, CellConnectorSpec, CellSize, ColorspacePreference,
    ImageAnchor, ImageBackdrop, ImageComposeSpec, ImageDiffMode, ImageDiffSpec, ImageFormat,
    InsertionLineSpec, RenderSpec, Rgb, TerminalEnv, Viewport, WedgeStyle, KITTY_DIVIDER_LINES,
};

use crate::cli::RendererMode;
use crate::detect;
use crate::syntax::{highlight_document, Lang, TokenKind};
use crate::theme::Theme;

const DEFAULT_WIDTH: usize = 120;
const RESET: &str = "\x1b[0m";
const SLOT_BASE: u32 = 0x00DB_4000;
const MAX_SLOTS: u32 = 250;

pub const PAGER_USAGE: &str = "\
usage: diffbandit pager [options]            (reads unified diff from stdin)
       diffbandit ext-diff [options] <path> <old-file> <old-hex> <old-mode> <new-file> <new-hex> <new-mode>
       diffbandit ext-diff [options] <left> <right>

Render a DiffBandit side-by-side ANSI diff to stdout for Lazygit (git.diffRenderers)
or any terminal pager.

Options:
  --dark | --light          Color palette (matches Lazygit's --{{colorScheme}})
  --theme NAME|PATH         Built-in preset, terminal, nvim, or custom theme file
  --transparent             Use terminal's native background color (omit header bg)
  --no-transparent          Force opaque header background
  --width N, -w N           Output width in columns (matches Lazygit's --width={{width}})
  --renderer=auto|kitty|cells
                            Connector renderer: auto-detect Kitty Bezier ribbons (default),
                            force Kitty graphics (--kitty), or Unicode cells (--cells)
  --kitty | --cells         Shorthand for --renderer=kitty / --renderer=cells
  --context N, -U N         Unchanged context lines around hunks in ext-diff (default: 3)
  --full                    Show full file without folding unchanged lines (ext-diff)
  --smart | --no-smart      Enable/disable structured & lockfile Smart Diff (default: auto lockfiles)
  --moves | --no-moves      Enable/disable within-file moved-block detection (default: on)
  --syntax | --no-syntax    Enable/disable syntax highlighting (default: on)
  --color=always|auto|never Control ANSI color output (default: always)
  --no-color                Disable ANSI colors
  --tab-width N             Tab expansion width (default: 4)
  --ignore-whitespace, -b   Ignore whitespace differences
  --paging=never            Accepted for delta compatibility (always non-paging)
  --side-by-side            Accepted for delta compatibility (always side-by-side)
  -h, --help                Show this help
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PagerMode {
    Pager,
    ExtDiff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmartMode {
    Auto,
    Force,
    Off,
}

#[derive(Debug, Clone)]
pub struct PagerOptions {
    pub dark: bool,
    pub dark_explicit: bool,
    pub theme: Option<String>,
    pub transparent: Option<bool>,
    pub width: usize,
    pub renderer: RendererMode,
    pub context: isize,
    pub full: bool,
    pub smart: SmartMode,
    pub moves: bool,
    pub syntax: bool,
    pub color: bool,
    pub tab_width: usize,
    pub ignore_whitespace: bool,
    pub help: bool,
    pub positionals: Vec<String>,
}

impl Default for PagerOptions {
    fn default() -> Self {
        let width = std::env::var("COLUMNS")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_WIDTH);
        let color = std::env::var("NO_COLOR").map(|v| v.is_empty()).unwrap_or(true);
        let renderer = match std::env::var("DIFFBANDIT_CONNECTOR_RENDERER")
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("kitty") => RendererMode::Kitty,
            Some("cells") => RendererMode::Cells,
            _ => RendererMode::Auto,
        };
        Self {
            dark: true,
            dark_explicit: false,
            theme: None,
            transparent: None,
            width,
            renderer,
            context: 3,
            full: false,
            smart: SmartMode::Auto,
            moves: true,
            syntax: true,
            color,
            tab_width: 4,
            ignore_whitespace: false,
            help: false,
            positionals: Vec::new(),
        }
    }
}

pub fn parse_pager_args(mode: PagerMode, args: &[String]) -> Result<PagerOptions, String> {
    let mut opts = PagerOptions::default();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if mode == PagerMode::ExtDiff && !opts.positionals.is_empty() {
            opts.positionals.push(a.clone());
            i += 1;
            continue;
        }
        if a == "--" {
            opts.positionals.extend(args[i + 1..].iter().cloned());
            break;
        }
        match a.as_str() {
            "-h" | "--help" => {
                opts.help = true;
                i += 1;
            }
            "--dark" => {
                opts.dark = true;
                opts.dark_explicit = true;
                i += 1;
            }
            "--light" => {
                opts.dark = false;
                opts.dark_explicit = true;
                i += 1;
            }
            "--transparent" => {
                opts.transparent = Some(true);
                i += 1;
            }
            "--no-transparent" => {
                opts.transparent = Some(false);
                i += 1;
            }
            "--theme" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "--theme requires a theme name or path".to_string())?;
                opts.theme = Some(raw.clone());
                i += 2;
            }
            _ if a.starts_with("--theme=") => {
                let val = &a["--theme=".len()..];
                if val.is_empty() {
                    return Err("--theme requires a theme name or path".to_string());
                }
                opts.theme = Some(val.to_string());
                i += 1;
            }
            "--compact" | "--side-by-side" | "--paging=never" => {
                i += 1;
            }
            "--paging" => {
                i += if i + 1 < args.len() { 2 } else { 1 };
            }
            "--kitty" => {
                opts.renderer = RendererMode::Kitty;
                i += 1;
            }
            "--cells" => {
                opts.renderer = RendererMode::Cells;
                i += 1;
            }
            "--full" => {
                opts.full = true;
                i += 1;
            }
            "--smart" => {
                opts.smart = SmartMode::Force;
                i += 1;
            }
            "--no-smart" => {
                opts.smart = SmartMode::Off;
                i += 1;
            }
            "--moves" => {
                opts.moves = true;
                i += 1;
            }
            "--no-moves" => {
                opts.moves = false;
                i += 1;
            }
            "--syntax" => {
                opts.syntax = true;
                i += 1;
            }
            "--no-syntax" => {
                opts.syntax = false;
                i += 1;
            }
            "--no-color" => {
                opts.color = false;
                i += 1;
            }
            "--ignore-whitespace" | "-b" => {
                opts.ignore_whitespace = true;
                i += 1;
            }
            "--width" | "-w" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| format!("{a} requires a positive integer"))?;
                let v: usize = raw
                    .parse()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or_else(|| format!("{a} requires a positive integer"))?;
                opts.width = v;
                i += 2;
            }
            "--context" | "-U" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| format!("{a} requires an integer"))?;
                opts.context = raw
                    .parse()
                    .map_err(|_| format!("{a} requires an integer"))?;
                i += 2;
            }
            "--tab-width" | "--tabs" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| format!("{a} requires a positive integer"))?;
                let v: usize = raw
                    .parse()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or_else(|| format!("{a} requires a positive integer"))?;
                opts.tab_width = v;
                i += 2;
            }
            "--renderer" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "--renderer requires auto, kitty, or cells".to_string())?;
                opts.renderer = match raw.as_str() {
                    "auto" => RendererMode::Auto,
                    "kitty" => RendererMode::Kitty,
                    "cells" => RendererMode::Cells,
                    v => return Err(format!("invalid --renderer value: {v}")),
                };
                i += 2;
            }
            "--color" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "--color requires always, auto, or never".to_string())?;
                opts.color = match raw.as_str() {
                    "never" => false,
                    "always" | "auto" => true,
                    v => return Err(format!("invalid --color value: {v}")),
                };
                i += 2;
            }
            _ if a.starts_with("--renderer=") => {
                let v = &a["--renderer=".len()..];
                opts.renderer = match v {
                    "auto" => RendererMode::Auto,
                    "kitty" => RendererMode::Kitty,
                    "cells" => RendererMode::Cells,
                    _ => return Err(format!("invalid --renderer value: {v}")),
                };
                i += 1;
            }
            _ if a.starts_with("--color=") => {
                let v = &a["--color=".len()..];
                opts.color = match v {
                    "never" => false,
                    "always" | "auto" => true,
                    _ => return Err(format!("invalid --color value: {v}")),
                };
                i += 1;
            }
            _ if a.starts_with("--width=") => {
                let v: usize = a["--width=".len()..]
                    .parse()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or_else(|| format!("invalid --width value: {a}"))?;
                opts.width = v;
                i += 1;
            }
            _ if a.starts_with("--context=") => {
                opts.context = a["--context=".len()..]
                    .parse()
                    .map_err(|_| format!("invalid --context value: {a}"))?;
                i += 1;
            }
            _ if a.starts_with("-U") && a.len() > 2 => {
                opts.context = a[2..]
                    .parse()
                    .map_err(|_| format!("invalid -U value: {a}"))?;
                i += 1;
            }
            _ if a.starts_with("--tab-width=") || a.starts_with("--tabs=") => {
                let raw = a
                    .strip_prefix("--tab-width=")
                    .or_else(|| a.strip_prefix("--tabs="))
                    .unwrap_or("");
                let v: usize = raw
                    .parse()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or_else(|| format!("invalid tab width: {a}"))?;
                opts.tab_width = v;
                i += 1;
            }
            _ if a.starts_with('-') && a.len() > 1 => {
                return Err(format!("unknown option: {a}"));
            }
            _ => {
                opts.positionals.push(a.clone());
                i += 1;
            }
        }
    }
    opts.width = opts.width.max(20);
    opts.tab_width = opts.tab_width.max(1);
    Ok(opts)
}

/// Entry point invoked from `main()` for `diffbandit pager` / `diffbandit ext-diff`.
pub fn run_cli(mode: PagerMode, args: &[String]) -> i32 {
    let opts = match parse_pager_args(mode, args) {
        Ok(o) => o,
        Err(err) => {
            let sub = if mode == PagerMode::Pager {
                "pager"
            } else {
                "ext-diff"
            };
            eprintln!("diffbandit {sub}: {err}");
            return 2;
        }
    };
    if opts.help {
        print!("{PAGER_USAGE}");
        return 0;
    }

    let cfg = crate::config::load_config().unwrap_or_default();
    let has_custom_theme = opts.theme.is_some()
        || (!opts.dark_explicit
            && (std::env::var("DIFFBANDIT_THEME")
                .ok()
                .is_some_and(|s| !s.trim().is_empty())
                || cfg.theme_name.is_some()));
    let mut theme = if has_custom_theme {
        match crate::config::resolve_theme(
            opts.theme.as_deref(),
            opts.transparent,
            &cfg,
            &crate::detect::TerminalPalette::default(),
        ) {
            Ok(t) => t,
            Err(err) => {
                eprintln!("diffbandit: {err}");
                return 2;
            }
        }
    } else {
        let mut t = Theme::load_pager(opts.dark);
        cfg.theme_overrides.apply_to(&mut t);
        t.transparent = opts
            .transparent
            .or_else(|| crate::config::parse_env_bool("DIFFBANDIT_TRANSPARENT"))
            .or(cfg.transparent)
            .unwrap_or(false);
        t
    };
    if let Some(tr) = opts.transparent {
        theme.transparent = tr;
    }
    let mut ksess = if opts.color && opts.renderer != RendererMode::Cells {
        KittyPagerSession::detect(opts.renderer)
    } else {
        None
    };

    let result = match mode {
        PagerMode::Pager => {
            if opts.positionals.len() == 2 {
                render_ext_diff(&opts.positionals, &opts, &theme, ksess.as_mut())
            } else {
                let mut input = String::new();
                if let Err(err) = io::stdin().read_to_string(&mut input) {
                    Err(format!("failed to read stdin: {err}"))
                } else {
                    let blocks = parse_unified_diff(&input);
                    Ok(render_blocks(&blocks, &opts, &theme, ksess.as_mut()))
                }
            }
        }
        PagerMode::ExtDiff => render_ext_diff(&opts.positionals, &opts, &theme, ksess.as_mut()),
    };

    match result {
        Ok(output) => {
            if let Some(ref mut s) = ksess {
                s.flush_to_tty();
            }
            if !output.is_empty() {
                let mut stdout = io::stdout().lock();
                let _ = stdout.write_all(output.as_bytes());
                let _ = stdout.flush();
            }
            0
        }
        Err(err) => {
            let sub = if mode == PagerMode::Pager {
                "pager"
            } else {
                "ext-diff"
            };
            eprintln!("diffbandit {sub}: {err}");
            1
        }
    }
}

// ---------------------------------------------------------------------------
// Out-of-band Kitty graphics transport (host TTY discovery + band chunking)
// ---------------------------------------------------------------------------

pub struct KittyPagerSession {
    tty_path: Option<String>,
    cell: CellSize,
    cols: usize,
    use_tmux: bool,
    display_p3: bool,
    slot: u32,
    wire_parts: Vec<String>,
}

impl KittyPagerSession {
    pub fn detect(mode: RendererMode) -> Option<Self> {
        if mode == RendererMode::Cells {
            return None;
        }
        if mode == RendererMode::Auto && !env_supports_kitty() {
            return None;
        }
        let tty_path = find_host_tty(mode == RendererMode::Kitty)?;
        let use_tmux = std::env::var("TMUX").is_ok_and(|v| !v.is_empty());
        let tmux_cell = if use_tmux {
            detect::query_tmux().and_then(|i| i.cell)
        } else {
            None
        };
        let cell = measure_cell_size(Some(&tty_path), tmux_cell);
        let divider_px = kitty_divider_px(KITTY_DIVIDER_LINES, cell);
        let curve_cols = (divider_px / (cell.w.max(1) as f64)).ceil().max(1.0) as usize;
        let cs = detect_image_colorspace(ColorspacePreference::Auto, TerminalEnv::from_process(None));
        Some(Self {
            tty_path: Some(tty_path),
            cell,
            cols: curve_cols + 2,
            use_tmux,
            display_p3: cs == diffbandit_gfx::ImageColorspace::DisplayP3,
            slot: 0,
            wire_parts: Vec::new(),
        })
    }

    #[cfg(test)]
    fn for_test(cell: CellSize) -> Self {
        let divider_px = kitty_divider_px(KITTY_DIVIDER_LINES, cell);
        let curve_cols = (divider_px / (cell.w.max(1) as f64)).ceil().max(1.0) as usize;
        Self {
            tty_path: None,
            cell,
            cols: curve_cols + 2,
            use_tmux: false,
            display_p3: false,
            slot: 0,
            wire_parts: Vec::new(),
        }
    }

    fn next_id(&mut self) -> u32 {
        self.slot = (self.slot % MAX_SLOTS) + 1;
        SLOT_BASE + self.slot
    }

    fn flush_to_tty(&mut self) {
        if self.wire_parts.is_empty() {
            return;
        }
        let payload = self.wire_parts.concat();
        self.wire_parts.clear();
        if let Some(ref path) = self.tty_path {
            if let Ok(mut fh) = OpenOptions::new().write(true).open(path) {
                let _ = fh.write_all(payload.as_bytes());
                let _ = fh.flush();
            }
        }
    }

    fn render_ribbon_placeholders(
        &mut self,
        hunks: &[Hunk],
        moves: &[MovedBlock],
        total_rows: usize,
        theme: &Theme,
    ) -> Vec<String> {
        let mut per_row = vec![" ".repeat(self.cols); total_rows];
        let max_rows = kitty::MAX_INDEX + 1;
        let cs = if self.display_p3 {
            diffbandit_gfx::ImageColorspace::DisplayP3
        } else {
            diffbandit_gfx::ImageColorspace::Srgb
        };
        let palette = theme.ribbons.convert(cs);
        let mut cell = self.cell;
        if cell.w < 14 && cell.h < 28 {
            cell = CellSize::new(cell.w * 2, cell.h * 2);
        }

        let mut band_start = 1usize;
        while band_start <= total_rows {
            let band_rows = max_rows.min(total_rows - band_start + 1);
            let mut ribbons = ribbons_from_hunks_and_moves(
                hunks,
                moves,
                Viewport {
                    left_topline: band_start as f64,
                    right_topline: band_start as f64,
                    rows: band_rows,
                    active_chunk: None,
                    mirror: false,
                },
                None,
            );
            for r in &mut ribbons {
                if r.is_move && !r.active {
                    r.alpha = 0.55;
                }
            }
            if !ribbons.is_empty() {
                let capped = cap_cell(cell, self.cols, band_rows, 4_000_000);
                let inner = (self.cols.saturating_sub(2).max(1) as f64) * (capped.w as f64);
                let curve_w = inner.min(kitty_divider_px(KITTY_DIVIDER_LINES, capped));
                let curve_x0 = if self.cols > 2 { capped.w as f64 } else { 0.0 } + (inner - curve_w) / 2.0;

                let mut spec = RenderSpec::new(self.cols as u32, band_rows as u32, capped, palette);
                spec.curve_x0 = Some(curve_x0);
                spec.curve_w = Some(curve_w);
                spec.insertion_line = InsertionLineSpec {
                    thickness: 1.0 / 11.0,
                    offset: 1.0 / 14.0,
                };
                let img = render_ribbons(&ribbons, &spec);
                let id = self.next_id();
                self.queue_rgba_image(id, &img.pixels, img.width, img.height, self.cols as u32, band_rows as u32);
                let fg = placeholder_fg(id);
                for r in 0..band_rows {
                    if let Some(run) = kitty::placeholder_run(r, 0, self.cols) {
                        per_row[band_start - 1 + r] = format!("{fg}{run}{RESET}");
                    }
                }
            }
            band_start += band_rows;
        }
        per_row
    }

    fn render_image_diff(
        &mut self,
        left_bytes: &[u8],
        right_bytes: &[u8],
        path: &str,
        width: usize,
        dark: bool,
        theme: &Theme,
    ) -> Option<(String, Vec<String>)> {
        let lfmt = detect_format_bytes(left_bytes);
        let rfmt = detect_format_bytes(right_bytes);
        let fallback_fmt = diffbandit_gfx::detect_format_path(path);
        let left_img = if !left_bytes.is_empty() {
            decode_image_bytes(
                left_bytes,
                if lfmt != ImageFormat::Unknown { lfmt } else { fallback_fmt },
                2048,
            )
        } else {
            None
        };
        let right_img = if !right_bytes.is_empty() {
            decode_image_bytes(
                right_bytes,
                if rfmt != ImageFormat::Unknown { rfmt } else { fallback_fmt },
                2048,
            )
        } else {
            None
        };
        if left_img.is_none() && right_img.is_none() {
            return None;
        }

        let analysis = analyze_image_diff(
            left_img.as_ref(),
            right_img.as_ref(),
            &ImageDiffSpec {
                anchor: ImageAnchor::Center,
                threshold: 0.1,
                ..ImageDiffSpec::default()
            },
        );
        let cols = width.clamp(20, kitty::MAX_INDEX + 1) as u32;
        let iw = left_img
            .as_ref()
            .map_or(1, |i| i.width)
            .max(right_img.as_ref().map_or(1, |i| i.width));
        let ih = left_img
            .as_ref()
            .map_or(1, |i| i.height)
            .max(right_img.as_ref().map_or(1, |i| i.height));
        let aspect_rows =
            (((cols as f64 * self.cell.w as f64 * 0.48) * (ih as f64 / iw.max(1) as f64))
                / (self.cell.h.max(1) as f64))
            .ceil() as u32;
        let rows = aspect_rows.clamp(6, 22);

        let spec = ImageComposeSpec {
            cols,
            rows,
            cell_w: self.cell.w,
            cell_h: self.cell.h,
            mode: ImageDiffMode::SideBySide,
            backdrop: if dark {
                ImageBackdrop::CheckerDark
            } else {
                ImageBackdrop::CheckerLight
            },
            anchor: ImageAnchor::Center,
            show_boxes: true,
            display_p3: self.display_p3,
            theme_bg: theme.bg,
            transparent_bg: theme.transparent,
            divider_color: theme.border,
            ..ImageComposeSpec::default()
        };
        let id = self.next_id();
        let del = kitty::delete(id);
        let del_wrapped = if self.use_tmux {
            kitty::wrap_tmux_passthrough(&del)
        } else {
            del
        };
        let (wire, w, h) = compose_image_diff_kitty(
            left_img.as_ref(),
            right_img.as_ref(),
            Some(&analysis),
            &spec,
            id,
            true,
            self.use_tmux,
        );
        if w == 0 || h == 0 || wire.is_empty() {
            return None;
        }
        self.wire_parts.push(format!("{del_wrapped}{wire}"));

        let fg = placeholder_fg(id);
        let mut out_rows = Vec::with_capacity(rows as usize);
        for r in 0..rows as usize {
            if let Some(run) = kitty::placeholder_run(r, 0, cols as usize) {
                out_rows.push(format!("{fg}{run}{RESET}"));
            }
        }
        let ldim = left_img
            .as_ref()
            .map(|i| format!("{}×{}", i.width, i.height))
            .unwrap_or_else(|| "none".to_string());
        let rdim = right_img
            .as_ref()
            .map(|i| format!("{}×{}", i.width, i.height))
            .unwrap_or_else(|| "none".to_string());
        let rc = analysis.regions.len();
        let summary = format!(
            "Image diff: {ldim} → {rdim} · {:.2}% changed · {rc} {}",
            analysis.changed_ratio * 100.0,
            if rc == 1 { "region" } else { "regions" }
        );
        Some((summary, out_rows))
    }

    fn queue_rgba_image(
        &mut self,
        id: u32,
        rgba: &[u8],
        w_px: u32,
        h_px: u32,
        cols: u32,
        rows: u32,
    ) {
        let del = kitty::delete(id);
        let del_wrapped = if self.use_tmux {
            kitty::wrap_tmux_passthrough(&del)
        } else {
            del
        };
        let z = zlib::compress_zlib(rgba);
        let (payload, compressed) = if z.len() < rgba.len() {
            (z.as_slice(), true)
        } else {
            (rgba, false)
        };
        let mut tx = kitty::TransmitOptions::direct(id, w_px, h_px, cols, rows, payload, compressed);
        tx.quiet = 2;
        let chunks = kitty::transmit_virtual(&tx);
        let body = if self.use_tmux {
            kitty::wrap_tmux_all(&chunks)
        } else {
            chunks.concat()
        };
        self.wire_parts.push(format!("{del_wrapped}{body}"));
    }
}

fn placeholder_fg(id: u32) -> String {
    let rgb = kitty::id_to_rgb(id);
    format!("\x1b[0;38;2;{};{};{}m", rgb.r, rgb.g, rgb.b)
}

fn cap_cell(cell: CellSize, cols: usize, rows: usize, max_px: usize) -> CellSize {
    let area = cols
        .saturating_mul(cell.w as usize)
        .saturating_mul(rows)
        .saturating_mul(cell.h as usize);
    if area > max_px && area > 0 {
        let scale = (max_px as f64 / area as f64).sqrt();
        CellSize::new(
            ((cell.w as f64 * scale).floor() as u32).max(1),
            ((cell.h as f64 * scale).floor() as u32).max(1),
        )
    } else {
        cell
    }
}

fn env_supports_kitty() -> bool {
    let tp = std::env::var("TERM_PROGRAM")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(tp.as_str(), "rex" | "ghostty" | "kitty") {
        return true;
    }
    for k in ["REX_BLOCK", "KITTY_WINDOW_ID", "GHOSTTY_RESOURCES_DIR"] {
        if std::env::var(k).is_ok_and(|v| !v.is_empty()) {
            return true;
        }
    }
    let term = std::env::var("TERM").unwrap_or_default().to_ascii_lowercase();
    term.contains("kitty") || term.contains("ghostty")
}

fn is_tty_path(p: &str) -> bool {
    p.starts_with("/dev/pts/")
        || p.starts_with("/dev/ttys")
        || (p.starts_with("/dev/tty") && p.len() > "/dev/tty".len())
}

fn select_ancestor_tty(
    own_stdout: Option<&str>,
    first_ancestor_tty: Option<String>,
    lazygit_tty: Option<String>,
) -> Option<String> {
    lazygit_tty
        .or(first_ancestor_tty)
        .or_else(|| own_stdout.map(str::to_string))
}

fn inspect_ancestors(own_stdout: Option<&str>) -> (Option<String>, bool) {
    #[cfg(target_os = "linux")]
    {
        let mut cur = std::process::id();
        let mut seen = HashSet::new();
        let mut outer_tty = None;
        let mut lazygit_tty = None;
        let mut under_lazygit = false;
        while cur > 1 && seen.insert(cur) {
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{cur}/stat")) else {
                break;
            };
            let Some(lp) = stat.find('(') else { break };
            let Some(rp) = stat.rfind(')') else { break };
            let is_lazygit = stat[lp + 1..rp].eq_ignore_ascii_case("lazygit");
            if is_lazygit {
                under_lazygit = true;
            }
            let ppid = stat[rp + 2..]
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            if outer_tty.is_none() || is_lazygit {
                for fd in [1u32, 0, 2] {
                    if let Ok(target) = std::fs::read_link(format!("/proc/{cur}/fd/{fd}")) {
                        if let Some(s) = target.to_str() {
                            if is_tty_path(s) && own_stdout != Some(s) {
                                if is_lazygit {
                                    lazygit_tty = Some(s.to_string());
                                } else if outer_tty.is_none() {
                                    outer_tty = Some(s.to_string());
                                }
                                break;
                            }
                        }
                    }
                }
            }
            cur = ppid;
        }
        (
            select_ancestor_tty(own_stdout, outer_tty, lazygit_tty),
            under_lazygit,
        )
    }
    #[cfg(target_os = "macos")]
    {
        let mut cur = std::process::id();
        let mut seen = HashSet::new();
        let mut outer_tty = None;
        let mut lazygit_tty = None;
        let mut under_lazygit = false;
        while cur > 1 && seen.insert(cur) {
            let Ok(out) = std::process::Command::new("ps")
                .args(["-o", "ppid=,tty=,comm=", "-p", &cur.to_string()])
                .output()
            else {
                break;
            };
            if !out.status.success() {
                break;
            }
            let line = String::from_utf8_lossy(&out.stdout);
            let mut parts = line.split_whitespace();
            let ppid = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let tty = parts.next().unwrap_or("?");
            let comm: String = parts.collect::<Vec<_>>().join(" ");
            let is_lazygit = comm.to_ascii_lowercase().contains("lazygit");
            if is_lazygit {
                under_lazygit = true;
            }
            if (outer_tty.is_none() || is_lazygit) && tty != "?" && tty != "??" {
                let full = if tty.starts_with("/dev/") {
                    tty.to_string()
                } else {
                    format!("/dev/{tty}")
                };
                if is_tty_path(&full) && own_stdout != Some(full.as_str()) {
                    if is_lazygit {
                        lazygit_tty = Some(full);
                    } else if outer_tty.is_none() {
                        outer_tty = Some(full);
                    }
                }
            }
            cur = ppid;
        }
        (
            select_ancestor_tty(own_stdout, outer_tty, lazygit_tty),
            under_lazygit,
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        (own_stdout.map(str::to_string), false)
    }
}

fn find_host_tty(allow_non_tty: bool) -> Option<String> {
    let own_stdout = if io::stdout().is_terminal() {
        #[cfg(target_os = "linux")]
        {
            std::fs::read_link("/proc/self/fd/1")
                .ok()
                .and_then(|p| p.to_str().map(str::to_string))
                .filter(|s| is_tty_path(s))
        }
        #[cfg(not(target_os = "linux"))]
        {
            Some("/dev/tty".to_string())
        }
    } else {
        None
    };

    let (candidate, under_lazygit) = inspect_ancestors(own_stdout.as_deref());
    if own_stdout.is_none() && !under_lazygit && !allow_non_tty {
        return None;
    }
    if let Some(ref p) = candidate {
        if OpenOptions::new().write(true).open(p).is_ok() {
            return Some(p.clone());
        }
    }
    if allow_non_tty && OpenOptions::new().write(true).open("/dev/tty").is_ok() {
        return Some("/dev/tty".to_string());
    }
    None
}

fn measure_cell_size(tty_path: Option<&str>, tmux_cell: Option<CellSize>) -> CellSize {
    #[cfg(unix)]
    if let Some(path) = tty_path {
        if let Ok(file) = std::fs::File::open(path) {
            if let Ok(ws) = rustix::termios::tcgetwinsize(&file) {
                if ws.ws_xpixel > 0 && ws.ws_ypixel > 0 && ws.ws_col > 0 && ws.ws_row > 0 {
                    let cw = (ws.ws_xpixel as u32) / (ws.ws_col as u32);
                    let ch = (ws.ws_ypixel as u32) / (ws.ws_row as u32);
                    if cw > 0 && ch > 0 {
                        return CellSize::new(cw, ch);
                    }
                }
            }
        }
    }
    let _ = tty_path;
    if let Some(c) = tmux_cell {
        return c;
    }
    if let Ok(ws) = crossterm::terminal::window_size() {
        if ws.width > 0 && ws.height > 0 && ws.columns > 0 && ws.rows > 0 {
            let cw = (ws.width as u32) / (ws.columns as u32);
            let ch = (ws.height as u32) / (ws.rows as u32);
            if cw > 0 && ch > 0 {
                return CellSize::new(cw, ch);
            }
        }
    }
    CellSize::HIDPI_ESTIMATE
}

// ---------------------------------------------------------------------------
// ANSI / display-width helpers (strictly gocui-safe SGR)
// ---------------------------------------------------------------------------

fn sgr(fg: Option<Rgb>, bg: Option<Rgb>, bold: bool, underline: bool, italic: bool) -> String {
    let mut s = String::from("\x1b[0");
    if bold {
        s.push_str(";1");
    }
    if italic {
        s.push_str(";3");
    }
    if underline {
        s.push_str(";4");
    }
    if let Some(c) = fg {
        let _ = write!(s, ";38;2;{};{};{}", c.r, c.g, c.b);
    }
    if let Some(c) = bg {
        let _ = write!(s, ";48;2;{};{};{}", c.r, c.g, c.b);
    }
    s.push('m');
    s
}

fn paint(
    text: &str,
    color: bool,
    fg: Option<Rgb>,
    bg: Option<Rgb>,
    bold: bool,
    underline: bool,
    italic: bool,
) -> String {
    if !color || text.is_empty() || (fg.is_none() && bg.is_none() && !bold && !underline && !italic)
    {
        return text.to_string();
    }
    format!("{}{text}{RESET}", sgr(fg, bg, bold, underline, italic))
}

fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp < 0x20 || cp == 0x7f {
        return 0;
    }
    if cp < 0x7f {
        return 1;
    }
    // Wide CJK / fullwidth / emoji ranges.
    if (0x1100..=0x115f).contains(&cp)
        || (0x2e80..=0xa4cf).contains(&cp)
        || (0xac00..=0xd7a3).contains(&cp)
        || (0xf900..=0xfaff).contains(&cp)
        || (0xfe10..=0xfe6f).contains(&cp)
        || (0xff01..=0xff60).contains(&cp)
        || (0xffe0..=0xffe6).contains(&cp)
        || (0x1f300..=0x1faff).contains(&cp)
        || (0x20000..=0x3fffd).contains(&cp)
    {
        return 2;
    }
    // Zero-width combining marks.
    if (0x0300..=0x036f).contains(&cp) || (0xfe00..=0xfe0f).contains(&cp) {
        return 0;
    }
    1
}

fn str_display_width(s: &str) -> usize {
    s.chars().map(char_display_width).sum()
}

fn truncate_plain(s: &str, max_width: usize) -> (String, usize) {
    if max_width == 0 {
        return (String::new(), 0);
    }
    let w = str_display_width(s);
    if w <= max_width {
        return (s.to_string(), w);
    }
    if max_width == 1 {
        return ("…".to_string(), 1);
    }
    let limit = max_width - 1;
    let mut out = String::new();
    let mut cur_w = 0;
    for ch in s.chars() {
        let cw = char_display_width(ch);
        if cur_w + cw > limit {
            break;
        }
        out.push(ch);
        cur_w += cw;
    }
    out.push('…');
    (out, cur_w + 1)
}

fn format_num(num: Option<usize>, width: usize, align_left: bool) -> String {
    let Some(n) = num else {
        return " ".repeat(width);
    };
    let s = n.to_string();
    if s.len() >= width {
        return s[s.len() - width..].to_string();
    }
    let pad = " ".repeat(width - s.len());
    if align_left {
        format!("{s}{pad}")
    } else {
        format!("{pad}{s}")
    }
}

fn render_doc_sep(
    band_bg: Option<Rgb>,
    ul_color: Option<Rgb>,
    color: bool,
    theme: &Theme,
) -> String {
    if band_bg.is_some() {
        return paint(" ", color, None, band_bg, false, false, false);
    }
    if ul_color.is_some() {
        return paint("│", color, ul_color, None, false, true, false);
    }
    paint("│", color, Some(theme.border), None, false, false, false)
}

#[allow(clippy::too_many_arguments)]
fn render_code_cell(
    line: &str,
    pane_w: usize,
    color: bool,
    tab_width: usize,
    base_bg: Option<Rgb>,
    eol_bg: Option<Rgb>,
    bg_spans: Option<&[(usize, usize, Rgb)]>,
    tokens: Option<&[TokenKind]>,
    underline_color: Option<Rgb>,
    theme: &Theme,
) -> String {
    if pane_w == 0 {
        return String::new();
    }
    let underline = underline_color.is_some();
    if line.is_empty() {
        let pad = " ".repeat(pane_w);
        if color && (base_bg.is_some() || underline) {
            return format!("{}{pad}{RESET}", sgr(underline_color, base_bg, false, underline, false));
        }
        return pad;
    }

    let bytes = line.as_bytes();
    let mut byte_bg: Option<Vec<Option<Rgb>>> = None;
    if color {
        if let Some(sps) = bg_spans {
            if !sps.is_empty() {
                let mut v = vec![None; bytes.len()];
                for &(s, e, rgb) in sps {
                    let s0 = s.saturating_sub(1).min(bytes.len());
                    let e0 = e.min(bytes.len());
                    for slot in &mut v[s0..e0] {
                        *slot = Some(rgb);
                    }
                }
                byte_bg = Some(v);
            }
        }
    }

    struct Piece {
        text: String,
        w: usize,
        fg: Option<Rgb>,
        bg: Option<Rgb>,
    }

    let mut items: Vec<Piece> = Vec::new();
    let mut total_w = 0usize;
    for (byte_idx, ch) in line.char_indices() {
        let is_ws = ch == ' ' || ch == '\t';
        let fg = if underline && is_ws {
            underline_color
        } else {
            tokens
                .and_then(|t| t.get(byte_idx).copied())
                .filter(|&tk| tk != TokenKind::Normal)
                .map(|tk| tk.color(theme))
                .or(Some(theme.fg))
        };
        let bg = byte_bg
            .as_ref()
            .and_then(|v| v.get(byte_idx).copied().flatten())
            .or(base_bg);
        if ch == '\t' {
            let spaces = tab_width - (total_w % tab_width);
            items.push(Piece {
                text: " ".repeat(spaces),
                w: spaces,
                fg,
                bg,
            });
            total_w += spaces;
        } else if (ch as u32) < 0x20 || ch as u32 == 0x7f {
            items.push(Piece {
                text: " ".to_string(),
                w: 1,
                fg: underline_color.or(fg),
                bg,
            });
            total_w += 1;
        } else {
            let cw = char_display_width(ch);
            items.push(Piece {
                text: ch.to_string(),
                w: cw,
                fg,
                bg,
            });
            total_w += cw;
        }
    }

    let clipped = total_w > pane_w;
    let limit = if clipped { pane_w.saturating_sub(1) } else { pane_w };
    let tail_bg = eol_bg.or(base_bg);

    let mut out = String::new();
    let mut cur_w = 0usize;
    let mut active_fg: Option<Rgb> = None;
    let mut active_bg: Option<Rgb> = None;
    let mut active_ul = false;
    let mut styled = false;

    let mut emit = |text: &str, fg: Option<Rgb>, bg: Option<Rgb>, ul: bool| {
        if text.is_empty() {
            return;
        }
        if !color {
            out.push_str(text);
            return;
        }
        if !styled || fg != active_fg || bg != active_bg || ul != active_ul {
            if fg.is_none() && bg.is_none() && !ul {
                if styled {
                    out.push_str(RESET);
                    styled = false;
                }
            } else {
                out.push_str(&sgr(fg, bg, false, ul, false));
                styled = true;
            }
            active_fg = fg;
            active_bg = bg;
            active_ul = ul;
        }
        out.push_str(text);
    };

    for it in &items {
        if cur_w + it.w > limit {
            if it.text.starts_with(' ') && it.w > 1 && cur_w < limit {
                let take = limit - cur_w;
                emit(&" ".repeat(take), it.fg, it.bg, underline);
                cur_w += take;
            }
            break;
        }
        emit(&it.text, it.fg, it.bg, underline);
        cur_w += it.w;
    }

    if clipped && pane_w >= 1 {
        emit("…", underline_color.or(Some(theme.fg_dim)), tail_bg, underline);
        cur_w += 1;
    }
    if cur_w < pane_w {
        emit(&" ".repeat(pane_w - cur_w), underline_color, tail_bg, underline);
    }
    if styled {
        out.push_str(RESET);
    }
    out
}

// ---------------------------------------------------------------------------
// Section & File Rendering (reusing diffbandit-diff + diffbandit-gfx)
// ---------------------------------------------------------------------------

struct HeaderInfo<'a> {
    old_path: Option<&'a str>,
    new_path: Option<&'a str>,
    status: UnifiedFileStatus,
    old_mode: Option<&'a str>,
    new_mode: Option<&'a str>,
    similarity: Option<u8>,
    binary: bool,
    image: bool,
    smart_badge: Option<&'a str>,
    move_count: usize,
    added: usize,
    deleted: usize,
}

fn render_file_header(h: &HeaderInfo<'_>, opts: &PagerOptions, theme: &Theme, out: &mut Vec<String>) {
    let rule = paint(&"─".repeat(opts.width), opts.color, Some(theme.border), None, false, false, false);
    let title = match h.status {
        UnifiedFileStatus::Renamed | UnifiedFileStatus::Copied => {
            format!("{} → {}", h.old_path.unwrap_or(""), h.new_path.unwrap_or(""))
        }
        UnifiedFileStatus::Deleted => h.old_path.or(h.new_path).unwrap_or("").to_string(),
        _ => h.new_path.or(h.old_path).unwrap_or("").to_string(),
    };

    let mut badges: Vec<(String, Rgb)> = Vec::new();
    match h.status {
        UnifiedFileStatus::Added => badges.push(("[new]".to_string(), theme.ok)),
        UnifiedFileStatus::Deleted => badges.push(("[deleted]".to_string(), theme.error)),
        UnifiedFileStatus::Renamed => {
            let pct = h.similarity.map(|p| format!(" {p}%")).unwrap_or_default();
            badges.push((format!("[renamed{pct}]"), theme.accent));
        }
        UnifiedFileStatus::Copied => {
            let pct = h.similarity.map(|p| format!(" {p}%")).unwrap_or_default();
            badges.push((format!("[copied{pct}]"), theme.accent));
        }
        UnifiedFileStatus::Modified => {}
    }
    if let (Some(om), Some(nm)) = (h.old_mode, h.new_mode) {
        if om != nm {
            badges.push((format!("[{om} → {nm}]"), theme.fg_muted));
        }
    }
    if let Some(sb) = h.smart_badge {
        badges.push((format!("[{sb}]"), theme.accent));
    }
    if h.move_count > 0 {
        badges.push((format!("[{} moved]", h.move_count), theme.move_badge_fg));
    }
    if h.binary {
        badges.push((
            if h.image { "[image]" } else { "[binary]" }.to_string(),
            theme.fg_muted,
        ));
    }
    if h.added > 0 {
        badges.push((format!("+{}", h.added), theme.ok));
    }
    if h.deleted > 0 {
        badges.push((format!("-{}", h.deleted), theme.error));
    }

    let badges_w: usize = badges.iter().map(|(t, _)| 1 + str_display_width(t)).sum();
    let avail = opts.width.saturating_sub(2 + badges_w).max(4);
    let (clipped, title_w) = truncate_plain(&title, avail);
    let pad_w = opts.width.saturating_sub(1 + title_w + badges_w);

    let bar_bg = theme.surface_bg_bar();
    let mut line = paint(
        &format!(" {clipped}"),
        opts.color,
        Some(theme.fg),
        bar_bg,
        true,
        false,
        false,
    );
    for (text, fg) in &badges {
        line.push_str(&paint(
            &format!(" {text}"),
            opts.color,
            Some(*fg),
            bar_bg,
            false,
            false,
            false,
        ));
    }
    if pad_w > 0 {
        line.push_str(&paint(
            &" ".repeat(pad_w),
            opts.color,
            None,
            bar_bg,
            false,
            false,
            false,
        ));
    }
    out.push(line);
    out.push(rule);
}

fn render_separator(label: &str, opts: &PagerOptions, theme: &Theme, out: &mut Vec<String>) {
    let (text, tw) = truncate_plain(&format!(" {label} "), opts.width);
    let pad = " ".repeat(opts.width.saturating_sub(tw));
    out.push(paint(
        &format!("{text}{pad}"),
        opts.color,
        Some(theme.fold_fg),
        Some(theme.fold_bg),
        false,
        false,
        true,
    ));
}

fn kind_fill_rgb(kind: HunkKind, theme: &Theme) -> Rgb {
    match kind {
        HunkKind::Add => theme.ribbons.add.fill,
        HunkKind::Delete => theme.ribbons.delete.fill,
        HunkKind::Change => theme.ribbons.change.fill,
    }
}

fn kind_stroke_rgb(kind: HunkKind, theme: &Theme) -> Rgb {
    match kind {
        HunkKind::Add => theme.ribbons.add.border.unwrap_or(theme.ok),
        HunkKind::Delete => theme.ribbons.delete.border.unwrap_or(theme.error),
        HunkKind::Change => theme.ribbons.change.border.unwrap_or(theme.accent),
    }
}

struct PartialMoveSide {
    range: HunkSide,
    spans: BTreeMap<usize, Vec<LineSpan>>,
}

struct SectionData<'a> {
    left_lines: &'a [String],
    right_lines: &'a [String],
    left_start: usize,
    right_start: usize,
    left_eol: bool,
    right_eol: bool,
    hunks: Vec<Hunk>,
    moves: Vec<MovedBlock>,
    left_moved: Vec<PartialMoveSide>,
    right_moved: Vec<PartialMoveSide>,
    filename: Option<&'a str>,
    disable_syntax: bool,
    num_l: usize,
    num_r: usize,
}

fn render_section(
    sec: &SectionData<'_>,
    opts: &PagerOptions,
    theme: &Theme,
    ksess: Option<&mut KittyPagerSession>,
    out: &mut Vec<String>,
) {
    let left_n = sec.left_lines.len();
    let right_n = sec.right_lines.len();
    let total_rows = left_n.max(right_n);
    if total_rows == 0 {
        return;
    }

    if opts.width < 36 {
        render_section_narrow(sec, opts, theme, out);
        render_eol_notice(sec.left_eol, sec.right_eol, opts, theme, out);
        return;
    }

    let one_sided = left_n == 0 || right_n == 0;
    let chrome_no_conn = 4 + sec.num_l + sec.num_r;
    let use_kitty = opts.color && ksess.is_some() && !one_sided;

    // Build per-row hunk classification & origin maps directly from Hunks.
    let mut left_kind: Vec<Option<HunkKind>> = vec![None; left_n];
    let mut right_kind: Vec<Option<HunkKind>> = vec![None; right_n];
    let mut left_num_change: Vec<bool> = vec![false; left_n];
    let mut right_num_change: Vec<bool> = vec![false; right_n];
    let mut add_origin_left: HashSet<usize> = HashSet::new();
    let mut del_origin_right: HashSet<usize> = HashSet::new();
    let mut left_bg_spans: HashMap<usize, Vec<(usize, usize, Rgb)>> = HashMap::new();
    let mut right_bg_spans: HashMap<usize, Vec<(usize, usize, Rgb)>> = HashMap::new();
    let mut right_eol_bg: HashMap<usize, Rgb> = HashMap::new();

    // Moved row sets + intra-move edit spans (same-section + cross-hunk/cross-fold).
    let mut moved_left: HashSet<usize> = HashSet::new();
    let mut moved_right: HashSet<usize> = HashSet::new();
    for m in &sec.moves {
        for r in m.left.start..m.left.start + m.left.count {
            moved_left.insert(r);
        }
        for r in m.right.start..m.right.start + m.right.count {
            moved_right.insert(r);
        }
        if let Some(ref inner) = m.inner_spans {
            for (&ln, sps) in &inner.left {
                let entry = left_bg_spans.entry(ln).or_default();
                for sp in sps {
                    entry.push((sp.start, sp.end, theme.move_emph));
                }
            }
            for (&ln, sps) in &inner.right {
                let entry = right_bg_spans.entry(ln).or_default();
                for sp in sps {
                    entry.push((sp.start, sp.end, theme.move_emph));
                }
            }
        }
    }
    for lm in &sec.left_moved {
        for r in lm.range.start..lm.range.start + lm.range.count {
            moved_left.insert(r);
        }
        for (&ln, sps) in &lm.spans {
            let entry = left_bg_spans.entry(ln).or_default();
            for sp in sps {
                entry.push((sp.start, sp.end, theme.move_emph));
            }
        }
    }
    for rm in &sec.right_moved {
        for r in rm.range.start..rm.range.start + rm.range.count {
            moved_right.insert(r);
        }
        for (&ln, sps) in &rm.spans {
            let entry = right_bg_spans.entry(ln).or_default();
            for sp in sps {
                entry.push((sp.start, sp.end, theme.move_emph));
            }
        }
    }

    for h in &sec.hunks {
        match h.kind {
            HunkKind::Add => {
                for r in h.right.start..h.right.start + h.right.count {
                    if r >= 1 && r <= right_n {
                        right_kind[r - 1] = Some(HunkKind::Add);
                    }
                }
                if h.left.start >= 1 && h.left.start <= left_n && !moved_right.contains(&h.right.start) {
                    add_origin_left.insert(h.left.start);
                }
            }
            HunkKind::Delete => {
                for r in h.left.start..h.left.start + h.left.count {
                    if r >= 1 && r <= left_n {
                        left_kind[r - 1] = Some(HunkKind::Delete);
                    }
                }
                if h.right.start >= 1 && h.right.start <= right_n && !moved_left.contains(&h.left.start) {
                    del_origin_right.insert(h.right.start);
                }
            }
            HunkKind::Change => {
                for r in h.left.start..h.left.start + h.left.count {
                    if r >= 1 && r <= left_n {
                        left_kind[r - 1] = Some(HunkKind::Change);
                        left_num_change[r - 1] = true;
                    }
                }
                for r in h.right.start..h.right.start + h.right.count {
                    if r >= 1 && r <= right_n {
                        right_kind[r - 1] = Some(HunkKind::Change);
                        right_num_change[r - 1] = true;
                    }
                }
                if let Some(ref inner) = h.inner_spans {
                    for (&ln, sps) in &inner.left {
                        if !moved_left.contains(&ln) {
                            let entry = left_bg_spans.entry(ln).or_default();
                            for sp in sps {
                                entry.push((sp.start, sp.end, theme.emph_change));
                            }
                        }
                    }
                    for (&rn, sps) in &inner.right {
                        if !moved_right.contains(&rn) {
                            let rlen = sec.right_lines.get(rn.saturating_sub(1)).map_or(0, String::len);
                            let add_s = inner.add_start.get(&rn).copied();
                            let blue_end = add_s.map_or(rlen, |a| a.saturating_sub(1).min(rlen));
                            let entry = right_bg_spans.entry(rn).or_default();
                            for sp in sps {
                                let e = sp.end.min(blue_end);
                                if sp.start <= e {
                                    entry.push((sp.start, e, theme.emph_change));
                                }
                            }
                            if let Some(a) = add_s {
                                if a <= rlen {
                                    entry.push((a, rlen, theme.ribbons.add.fill));
                                    right_eol_bg.insert(rn, theme.ribbons.add.fill);
                                }
                            }
                        }
                    }
                } else {
                    let paired = h.left.count.min(h.right.count);
                    for k in 0..paired {
                        let ln = h.left.start + k;
                        let rn = h.right.start + k;
                        if moved_left.contains(&ln) || moved_right.contains(&rn) {
                            continue;
                        }
                        let ltxt = sec.left_lines.get(ln - 1).map(String::as_str).unwrap_or("");
                        let rtxt = sec.right_lines.get(rn - 1).map(String::as_str).unwrap_or("");
                        let sp = changed_spans(ltxt, rtxt);
                        if !sp.left.is_empty() {
                            let entry = left_bg_spans.entry(ln).or_default();
                            for s in sp.left {
                                entry.push((s.start, s.end, theme.emph_change));
                            }
                        }
                        let blue_end = sp
                            .add_start
                            .map_or(rtxt.len(), |a| a.saturating_sub(1).min(rtxt.len()));
                        let entry = right_bg_spans.entry(rn).or_default();
                        for s in sp.right_changes {
                            let e = s.end.min(blue_end);
                            if s.start <= e {
                                entry.push((s.start, e, theme.emph_change));
                            }
                        }
                        if let Some(a) = sp.add_start {
                            if a <= rtxt.len() {
                                entry.push((a, rtxt.len(), theme.ribbons.add.fill));
                                right_eol_bg.insert(rn, theme.ribbons.add.fill);
                            }
                        }
                    }
                }
            }
        }
    }

    let (conn_w, kitty_rows, cell_frame) = if use_kitty {
        let ks = ksess.expect("checked is_some");
        let rows = ks.render_ribbon_placeholders(&sec.hunks, &sec.moves, total_rows, theme);
        (ks.cols, Some(rows), None)
    } else if one_sided {
        (5usize, None, None)
    } else {
        let min_core = 3usize;
        let max_budget = opts.width.saturating_sub(chrome_no_conn + 22).max(min_core);
        let max_core = 11.min(opts.width / 12).min(max_budget).max(min_core);
        let paths = build_base_paths(&sec.hunks);
        let core_w = pressure_core_width(&paths, min_core, max_core, Some(total_rows));
        let mut cspec = CellConnectorSpec::new(1, 1, total_rows, core_w);
        cspec.wedge_style = WedgeStyle::Unicode;
        let frame = render_cell_connector_from_paths(&paths, &cspec);
        (frame.total_width, None, Some(frame))
    };

    let code_total = opts.width.saturating_sub(chrome_no_conn + conn_w).max(2);
    let left_w = code_total / 2;
    let right_w = code_total - left_w;

    let (left_tokens, right_tokens) = if opts.color && opts.syntax && !sec.disable_syntax {
        let lang = sec.filename.map(Lang::from_path).unwrap_or(Lang::Plain);
        if lang != Lang::Plain {
            (
                Some(highlight_document(sec.left_lines, lang)),
                Some(highlight_document(sec.right_lines, lang)),
            )
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    let left_offset = sec.left_start.saturating_sub(1);
    let right_offset = sec.right_start.saturating_sub(1);

    for r in 1..=total_rows {
        let lline = sec.left_lines.get(r - 1).map(String::as_str).unwrap_or("");
        let (lbg, lnum_bg, lul) = if moved_left.contains(&r) {
            (Some(theme.move_bg), Some(theme.move_bg), None)
        } else if r <= left_n {
            let bg = left_kind[r - 1].map(|k| kind_fill_rgb(k, theme));
            let nbg = if left_num_change[r - 1] {
                Some(theme.ribbons.change.fill)
            } else {
                bg
            };
            let ul = if add_origin_left.contains(&r) {
                Some(if use_kitty {
                    theme.ribbons.add.fill
                } else {
                    kind_stroke_rgb(HunkKind::Add, theme)
                })
            } else {
                None
            };
            (bg, nbg, ul)
        } else {
            (None, None, None)
        };

        let left_code = render_code_cell(
            lline,
            left_w,
            opts.color,
            opts.tab_width,
            lbg,
            lbg,
            left_bg_spans.get(&r).map(Vec::as_slice),
            left_tokens.as_ref().and_then(|v| v.get(r - 1)).map(Vec::as_slice),
            lul,
            theme,
        );
        let left_sep = render_doc_sep(lnum_bg.or(lbg), lul, opts.color, theme);
        let lnum_val = (r <= left_n).then_some(left_offset + r);
        let lnum_fg = lul
            .or_else(|| moved_left.contains(&r).then_some(theme.move_badge_fg))
            .unwrap_or(if lnum_bg.is_some() {
                theme.fg_muted
            } else {
                theme.fg_dim
            });
        let left_num = paint(
            &format!(" {}", format_num(lnum_val, sec.num_l, true)),
            opts.color,
            Some(lnum_fg),
            lnum_bg,
            false,
            lul.is_some(),
            false,
        );

        let conn_str = if let Some(ref kr) = kitty_rows {
            kr[r - 1].clone()
        } else if let Some(ref frame) = cell_frame {
            let mut s = String::new();
            for c in 0..frame.total_width {
                if let Some(cell) = frame.cell(r - 1, c) {
                    let is_wedge = matches!(cell.glyph, '◥' | '◤' | '◢' | '◣');
                    let fg = cell.fg_kind.map(|k| {
                        if is_wedge {
                            kind_fill_rgb(k, theme)
                        } else {
                            kind_stroke_rgb(k, theme)
                        }
                    });
                    let bg = cell.bg_kind.map(|k| kind_fill_rgb(k, theme));
                    let (ch, eff_fg) = if cell.glyph == ' ' && cell.ul_kind.is_some() {
                        ('▁', cell.ul_kind.map(|k| kind_stroke_rgb(k, theme)))
                    } else if cell.glyph == ' '
                        && cell.bg_kind.is_none()
                        && frame
                            .cell(r, c)
                            .is_some_and(|below| matches!(below.glyph, '◥' | '◤'))
                    {
                        let below_kind = frame.cell(r, c).and_then(|b| b.fg_kind);
                        ('▁', below_kind.map(|k| kind_stroke_rgb(k, theme)))
                    } else {
                        (cell.glyph, fg)
                    };
                    s.push_str(&paint(&ch.to_string(), opts.color, eff_fg, bg, false, false, false));
                } else {
                    s.push(' ');
                }
            }
            s
        } else {
            " ".repeat(conn_w)
        };

        let rline = sec.right_lines.get(r - 1).map(String::as_str).unwrap_or("");
        let (rbg, rnum_bg, rul) = if moved_right.contains(&r) {
            (Some(theme.move_bg), Some(theme.move_bg), None)
        } else if r <= right_n {
            let bg = right_kind[r - 1].map(|k| kind_fill_rgb(k, theme));
            let nbg = if right_num_change[r - 1] {
                Some(theme.ribbons.change.fill)
            } else {
                bg
            };
            let ul = if del_origin_right.contains(&r) {
                Some(if use_kitty {
                    theme.ribbons.delete.fill
                } else {
                    kind_stroke_rgb(HunkKind::Delete, theme)
                })
            } else {
                None
            };
            (bg, nbg, ul)
        } else {
            (None, None, None)
        };

        let rnum_val = (r <= right_n).then_some(right_offset + r);
        let rnum_fg = rul
            .or_else(|| moved_right.contains(&r).then_some(theme.move_badge_fg))
            .unwrap_or(if rnum_bg.is_some() {
                theme.fg_muted
            } else {
                theme.fg_dim
            });
        let right_num = paint(
            &format!("{} ", format_num(rnum_val, sec.num_r, false)),
            opts.color,
            Some(rnum_fg),
            rnum_bg,
            false,
            rul.is_some(),
            false,
        );
        let right_sep = render_doc_sep(rbg.or(rnum_bg), rul, opts.color, theme);
        let right_code = render_code_cell(
            rline,
            right_w,
            opts.color,
            opts.tab_width,
            rbg,
            right_eol_bg.get(&r).copied().or(rbg),
            right_bg_spans.get(&r).map(Vec::as_slice),
            right_tokens.as_ref().and_then(|v| v.get(r - 1)).map(Vec::as_slice),
            rul,
            theme,
        );

        out.push(format!(
            "{left_code}{left_sep}{left_num}{conn_str}{right_num}{right_sep}{right_code}"
        ));
    }

    render_eol_notice(sec.left_eol, sec.right_eol, opts, theme, out);
}

fn render_eol_notice(
    left_eol: bool,
    right_eol: bool,
    opts: &PagerOptions,
    theme: &Theme,
    out: &mut Vec<String>,
) {
    if !left_eol && right_eol {
        out.push(paint(
            "  ⏎ Left: No newline at end of file",
            opts.color,
            Some(theme.fg_muted),
            None,
            false,
            false,
            true,
        ));
    } else if !right_eol && left_eol {
        out.push(paint(
            "  ⏎ Right: No newline at end of file",
            opts.color,
            Some(theme.fg_muted),
            None,
            false,
            false,
            true,
        ));
    }
}

fn render_section_narrow(
    sec: &SectionData<'_>,
    opts: &PagerOptions,
    theme: &Theme,
    out: &mut Vec<String>,
) {
    let w = opts.width.max(10);
    let mut li = 1usize;
    let mut ri = 1usize;
    for h in &sec.hunks {
        let ctx_l_end = if h.left.count > 0 { h.left.start } else { h.left.start + 1 };
        while li < ctx_l_end && li <= sec.left_lines.len() {
            let (txt, _) = truncate_plain(&format!("  {}", sec.left_lines[li - 1]), w);
            out.push(txt);
            li += 1;
            ri += 1;
        }
        for k in 0..h.left.count {
            let idx = h.left.start + k;
            if let Some(l) = sec.left_lines.get(idx - 1) {
                let (txt, tw) = truncate_plain(&format!("- {l}"), w);
                out.push(paint(
                    &format!("{txt}{}", " ".repeat(w.saturating_sub(tw))),
                    opts.color,
                    Some(theme.fg),
                    Some(theme.ribbons.delete.fill),
                    false,
                    false,
                    false,
                ));
            }
            li = idx + 1;
        }
        for k in 0..h.right.count {
            let idx = h.right.start + k;
            if let Some(r) = sec.right_lines.get(idx - 1) {
                let (txt, tw) = truncate_plain(&format!("+ {r}"), w);
                out.push(paint(
                    &format!("{txt}{}", " ".repeat(w.saturating_sub(tw))),
                    opts.color,
                    Some(theme.fg),
                    Some(theme.ribbons.add.fill),
                    false,
                    false,
                    false,
                ));
            }
            ri = idx + 1;
        }
    }
    while li <= sec.left_lines.len() {
        let (txt, _) = truncate_plain(&format!("  {}", sec.left_lines[li - 1]), w);
        out.push(txt);
        li += 1;
    }
    let _ = ri;
}

fn hunk_stats(hunks: &[Hunk]) -> (usize, usize) {
    let (mut added, mut deleted) = (0, 0);
    for h in hunks {
        match h.kind {
            HunkKind::Add => added += h.right.count,
            HunkKind::Delete => deleted += h.left.count,
            HunkKind::Change => {
                added += h.right.count;
                deleted += h.left.count;
            }
        }
    }
    (added, deleted)
}

fn render_preamble(lines: &[String], opts: &PagerOptions, theme: &Theme, out: &mut Vec<String>) {
    for line in lines {
        if line.starts_with("commit ") {
            if let Some(paren) = line.find(" (") {
                out.push(format!(
                    "{} {}",
                    paint(&line[..paren], opts.color, Some(theme.accent), None, true, false, false),
                    paint(&line[paren + 1..], opts.color, Some(theme.accent_alt), None, true, false, false),
                ));
            } else {
                out.push(paint(line, opts.color, Some(theme.accent), None, true, false, false));
            }
        } else if line.starts_with("Author:")
            || line.starts_with("AuthorDate:")
            || line.starts_with("Commit:")
            || line.starts_with("CommitDate:")
            || line.starts_with("Date:")
            || line.starts_with("Merge:")
        {
            if let Some(colon) = line.find(':') {
                out.push(format!(
                    "{}{}",
                    paint(&line[..=colon], opts.color, Some(theme.fg_muted), None, true, false, false),
                    &line[colon + 1..]
                ));
            } else {
                out.push(line.clone());
            }
        } else {
            out.push(line.clone());
        }
    }
}

pub fn render_blocks(
    blocks: &[UnifiedBlock],
    opts: &PagerOptions,
    theme: &Theme,
    mut ksess: Option<&mut KittyPagerSession>,
) -> String {
    let mut out: Vec<String> = Vec::new();
    let diff_opts = DiffOptions {
        ignore_whitespace: opts.ignore_whitespace,
    };

    for (b_idx, block) in blocks.iter().enumerate() {
        match block {
            UnifiedBlock::Preamble(lines) => render_preamble(lines, opts, theme, &mut out),
            UnifiedBlock::RawFile { path, lines, .. } => {
                if b_idx > 0 {
                    out.push(String::new());
                }
                render_file_header(
                    &HeaderInfo {
                        old_path: Some(path),
                        new_path: Some(path),
                        status: UnifiedFileStatus::Modified,
                        old_mode: None,
                        new_mode: None,
                        similarity: None,
                        binary: false,
                        image: false,
                        smart_badge: None,
                        move_count: 0,
                        added: 0,
                        deleted: 0,
                    },
                    opts,
                    theme,
                    &mut out,
                );
                for line in lines {
                    let (clipped, cw) = truncate_plain(line, opts.width);
                    let pad = format!("{clipped}{}", " ".repeat(opts.width.saturating_sub(cw)));
                    if line.starts_with("@@@ ") {
                        out.push(paint(&pad, opts.color, Some(theme.fold_fg), Some(theme.fold_bg), false, false, false));
                    } else if line.starts_with('+') || line.starts_with(" +") {
                        out.push(paint(&pad, opts.color, Some(theme.fg), Some(theme.ribbons.add.fill), false, false, false));
                    } else if line.starts_with('-') || line.starts_with(" -") {
                        out.push(paint(&pad, opts.color, Some(theme.fg), Some(theme.ribbons.delete.fill), false, false, false));
                    } else {
                        out.push(clipped);
                    }
                }
            }
            UnifiedBlock::File(file) => {
                if b_idx > 0 && out.last().is_some_and(|l| !l.is_empty()) {
                    out.push(String::new());
                }
                render_unified_file(file, diff_opts, opts, theme, ksess.as_deref_mut(), &mut out);
            }
        }
    }

    if out.is_empty() {
        return String::new();
    }
    let mut res = out.join("\n");
    res.push('\n');
    res
}

fn unshift_spans(
    spans: &BTreeMap<usize, Vec<LineSpan>>,
    base: usize,
    limit: usize,
) -> BTreeMap<usize, Vec<LineSpan>> {
    let mut out = BTreeMap::new();
    for (&ln, sps) in spans {
        if ln > base {
            let nl = ln - base;
            if nl <= limit {
                out.insert(nl, sps.clone());
            }
        }
    }
    out
}

fn slice_moves_for_section(
    file_moves: &[MovedBlock],
    l_start: usize,
    l_end: usize,
    r_start: usize,
    r_end: usize,
) -> (Vec<MovedBlock>, Vec<PartialMoveSide>, Vec<PartialMoveSide>) {
    let mut local_moves = Vec::new();
    let mut left_moved = Vec::new();
    let mut right_moved = Vec::new();
    let l_len = if l_end >= l_start { l_end - l_start + 1 } else { 0 };
    let r_len = if r_end >= r_start { r_end - r_start + 1 } else { 0 };
    let lb = l_start.saturating_sub(1);
    let rb = r_start.saturating_sub(1);

    for m in file_moves {
        let ml_s = m.left.start;
        let ml_e = m.left.start + m.left.count.saturating_sub(1);
        let mr_s = m.right.start;
        let mr_e = m.right.start + m.right.count.saturating_sub(1);
        let l_in = l_len > 0 && ml_s >= l_start && ml_e <= l_end;
        let r_in = r_len > 0 && mr_s >= r_start && mr_e <= r_end;
        if l_in && r_in {
            let mut copy = m.clone();
            copy.left = HunkSide {
                start: ml_s - lb,
                count: m.left.count,
            };
            copy.right = HunkSide {
                start: mr_s - rb,
                count: m.right.count,
            };
            copy.inner_spans = m.inner_spans.as_ref().map(|ins| InnerSpans {
                left: unshift_spans(&ins.left, lb, l_len),
                right: unshift_spans(&ins.right, rb, r_len),
                add_start: BTreeMap::new(),
            });
            local_moves.push(copy);
        } else {
            if l_len > 0 && ml_e >= l_start && ml_s <= l_end {
                let cs = ml_s.max(l_start);
                let ce = ml_e.min(l_end);
                left_moved.push(PartialMoveSide {
                    range: HunkSide {
                        start: cs - lb,
                        count: ce - cs + 1,
                    },
                    spans: m
                        .inner_spans
                        .as_ref()
                        .map(|ins| unshift_spans(&ins.left, lb, l_len))
                        .unwrap_or_default(),
                });
            }
            if r_len > 0 && mr_e >= r_start && mr_s <= r_end {
                let cs = mr_s.max(r_start);
                let ce = mr_e.min(r_end);
                right_moved.push(PartialMoveSide {
                    range: HunkSide {
                        start: cs - rb,
                        count: ce - cs + 1,
                    },
                    spans: m
                        .inner_spans
                        .as_ref()
                        .map(|ins| unshift_spans(&ins.right, rb, r_len))
                        .unwrap_or_default(),
                });
            }
        }
    }
    (local_moves, left_moved, right_moved)
}

fn render_unified_file(
    file: &UnifiedFile,
    diff_opts: DiffOptions,
    opts: &PagerOptions,
    theme: &Theme,
    mut ksess: Option<&mut KittyPagerSession>,
    out: &mut Vec<String>,
) {
    struct PreparedHunk<'a> {
        uh: &'a diffbandit_diff::UnifiedHunk,
        hunks: Vec<Hunk>,
        moves: Vec<MovedBlock>,
        left_moved: Vec<PartialMoveSide>,
        right_moved: Vec<PartialMoveSide>,
    }

    let mut prepared: Vec<PreparedHunk<'_>> = Vec::with_capacity(file.hunks.len());
    let (mut total_added, mut total_deleted) = (0usize, 0usize);
    let (mut max_l, mut max_r) = (1usize, 1usize);

    for uh in &file.hunks {
        let hunks = compute_hunks_from_lines(
            &uh.left_lines,
            &uh.right_lines,
            diff_opts,
            Some(EolFlags {
                left: uh.left_eol,
                right: uh.right_eol,
            }),
        );
        let (a, d) = hunk_stats(&hunks);
        total_added += a;
        total_deleted += d;
        max_l = max_l.max(uh.left_start + uh.left_lines.len().saturating_sub(1));
        max_r = max_r.max(uh.right_start + uh.right_lines.len().saturating_sub(1));
        prepared.push(PreparedHunk {
            uh,
            hunks,
            moves: Vec::new(),
            left_moved: Vec::new(),
            right_moved: Vec::new(),
        });
    }

    // Detect moves once across all unified hunks of the file so cross-hunk
    // movements are recognized identically to ext-diff.
    let total_moves = if opts.moves && !prepared.is_empty() {
        let mut all_left: Vec<&str> = Vec::new();
        let mut all_right: Vec<&str> = Vec::new();
        let mut shifted_hunks: Vec<Hunk> = Vec::new();
        let mut l_spans: Vec<(usize, usize)> = Vec::with_capacity(prepared.len());
        let mut r_spans: Vec<(usize, usize)> = Vec::with_capacity(prepared.len());
        let mut h_seq = 0usize;

        for item in &prepared {
            let lb = all_left.len();
            let rb = all_right.len();
            l_spans.push((lb, item.uh.left_lines.len()));
            r_spans.push((rb, item.uh.right_lines.len()));
            all_left.extend(item.uh.left_lines.iter().map(String::as_str));
            all_right.extend(item.uh.right_lines.iter().map(String::as_str));
            for h in &item.hunks {
                h_seq += 1;
                let mut sh = h.clone();
                sh.index = h_seq;
                sh.left.start += lb;
                sh.right.start += rb;
                shifted_hunks.push(sh);
            }
        }

        let file_moves =
            detect_moved_blocks(&all_left, &all_right, &shifted_hunks, MoveOptions::default());
        let find_owner = |pos: usize, spans: &[(usize, usize)]| -> Option<(usize, usize, usize)> {
            for (idx, &(b, len)) in spans.iter().enumerate() {
                if pos > b && pos <= b + len {
                    return Some((idx, b, len));
                }
            }
            None
        };

        for m in &file_moves {
            let lo = find_owner(m.left.start, &l_spans);
            let ro = find_owner(m.right.start, &r_spans);
            match (lo, ro) {
                (Some((kl, lb, llen)), Some((kr, rb, rlen))) if kl == kr => {
                    let mut copy = m.clone();
                    copy.left = HunkSide {
                        start: m.left.start - lb,
                        count: m.left.count.min(llen.saturating_sub(m.left.start - lb - 1)),
                    };
                    copy.right = HunkSide {
                        start: m.right.start - rb,
                        count: m.right.count.min(rlen.saturating_sub(m.right.start - rb - 1)),
                    };
                    copy.inner_spans = m.inner_spans.as_ref().map(|ins| InnerSpans {
                        left: unshift_spans(&ins.left, lb, llen),
                        right: unshift_spans(&ins.right, rb, rlen),
                        add_start: BTreeMap::new(),
                    });
                    prepared[kl].moves.push(copy);
                }
                _ => {
                    if let Some((kl, lb, llen)) = lo {
                        prepared[kl].left_moved.push(PartialMoveSide {
                            range: HunkSide {
                                start: m.left.start - lb,
                                count: m.left.count.min(llen.saturating_sub(m.left.start - lb - 1)),
                            },
                            spans: m
                                .inner_spans
                                .as_ref()
                                .map(|ins| unshift_spans(&ins.left, lb, llen))
                                .unwrap_or_default(),
                        });
                    }
                    if let Some((kr, rb, rlen)) = ro {
                        prepared[kr].right_moved.push(PartialMoveSide {
                            range: HunkSide {
                                start: m.right.start - rb,
                                count: m.right.count.min(rlen.saturating_sub(m.right.start - rb - 1)),
                            },
                            spans: m
                                .inner_spans
                                .as_ref()
                                .map(|ins| unshift_spans(&ins.right, rb, rlen))
                                .unwrap_or_default(),
                        });
                    }
                }
            }
        }
        file_moves.len()
    } else {
        0
    };

    render_file_header(
        &HeaderInfo {
            old_path: file.old_path.as_deref(),
            new_path: file.new_path.as_deref(),
            status: file.status,
            old_mode: file.old_mode.as_deref(),
            new_mode: file.new_mode.as_deref(),
            similarity: file.similarity,
            binary: file.binary,
            image: false,
            smart_badge: None,
            move_count: total_moves,
            added: total_added,
            deleted: total_deleted,
        },
        opts,
        theme,
        out,
    );

    if file.binary {
        let notice = file.binary_notice.as_deref().unwrap_or("Binary files differ");
        out.push(paint(&format!("  {notice}"), opts.color, Some(theme.fg_muted), None, false, false, true));
        return;
    }

    if prepared.is_empty() {
        let note = match file.status {
            UnifiedFileStatus::Renamed => Some("File renamed without content changes".to_string()),
            UnifiedFileStatus::Copied => Some("File copied without content changes".to_string()),
            UnifiedFileStatus::Added => Some("Empty file added".to_string()),
            UnifiedFileStatus::Deleted => Some("Empty file deleted".to_string()),
            UnifiedFileStatus::Modified => match (&file.old_mode, &file.new_mode) {
                (Some(om), Some(nm)) if om != nm => Some(format!("File mode changed: {om} → {nm}")),
                _ => None,
            },
        };
        if let Some(msg) = note {
            out.push(paint(&format!("  {msg}"), opts.color, Some(theme.fg_muted), None, false, false, true));
        }
        return;
    }

    let min_num = if opts.width < 60 { 2 } else { 3 };
    let num_l = min_num.max(max_l.to_string().len());
    let num_r = min_num.max(max_r.to_string().len());
    let filename = file.new_path.as_deref().or(file.old_path.as_deref());

    for (idx, item) in prepared.into_iter().enumerate() {
        let uh = item.uh;
        if idx > 0 || uh.heading.is_some() || uh.left_start > 1 || uh.right_start > 1 {
            let range = format!(
                "@@ -{},{} +{},{} @@",
                uh.left_start, uh.left_count, uh.right_start, uh.right_count
            );
            let label = match &uh.heading {
                Some(hd) => format!("{range} {hd}"),
                None => range,
            };
            render_separator(&label, opts, theme, out);
        }
        render_section(
            &SectionData {
                left_lines: &uh.left_lines,
                right_lines: &uh.right_lines,
                left_start: uh.left_start,
                right_start: uh.right_start,
                left_eol: uh.left_eol,
                right_eol: uh.right_eol,
                hunks: item.hunks,
                moves: item.moves,
                left_moved: item.left_moved,
                right_moved: item.right_moved,
                filename,
                disable_syntax: false,
                num_l,
                num_r,
            },
            opts,
            theme,
            ksess.as_deref_mut(),
            out,
        );
    }
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    diffbandit_diff::hex::is_binary(bytes)
}

fn format_bytes(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0))
    }
}

fn split_decoded_lines(text: &str) -> (Vec<String>, bool) {
    if text.is_empty() {
        return (Vec::new(), true);
    }
    let eol = text.ends_with('\n');
    let body = text.strip_suffix('\n').unwrap_or(text);
    let lines = body
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_string())
        .collect();
    (lines, eol)
}

pub fn render_ext_diff(
    positionals: &[String],
    opts: &PagerOptions,
    theme: &Theme,
    mut ksess: Option<&mut KittyPagerSession>,
) -> Result<String, String> {
    let n = positionals.len();
    if n == 0 {
        return Err("ext-diff requires git external-diff arguments or <left> <right>".to_string());
    }
    if n == 1 {
        return Ok(format!("* Unmerged path {}\n", positionals[0]));
    }

    let (path, old_file, old_mode, new_file, new_mode, rename_to) = if n == 2 {
        (
            positionals[1].as_str(),
            positionals[0].as_str(),
            None,
            positionals[1].as_str(),
            None,
            None,
        )
    } else if n >= 7 {
        (
            positionals[0].as_str(),
            positionals[1].as_str(),
            (positionals[3] != ".").then_some(positionals[3].as_str()),
            positionals[4].as_str(),
            (positionals[6] != ".").then_some(positionals[6].as_str()),
            positionals.get(7).map(String::as_str),
        )
    } else {
        return Err(format!("ext-diff expected 2 or 7+ arguments, got {n}"));
    };

    let is_added = old_file == "/dev/null" || (n >= 7 && positionals[3] == ".");
    let is_deleted = new_file == "/dev/null" || (n >= 7 && positionals[6] == ".");
    let (status, old_path, new_path) = if is_added {
        (UnifiedFileStatus::Added, path, path)
    } else if is_deleted {
        (UnifiedFileStatus::Deleted, path, path)
    } else if let Some(rt) = rename_to.filter(|s| !s.is_empty() && *s != path) {
        (UnifiedFileStatus::Renamed, path, rt)
    } else {
        (UnifiedFileStatus::Modified, path, path)
    };

    let left_bytes = if is_added {
        Vec::new()
    } else {
        std::fs::read(Path::new(old_file))
            .map_err(|e| format!("failed to read {old_file}: {e}"))?
    };
    let right_bytes = if is_deleted {
        Vec::new()
    } else {
        std::fs::read(Path::new(new_file))
            .map_err(|e| format!("failed to read {new_file}: {e}"))?
    };

    let is_img = is_image_path(new_path)
        || detect_format_bytes(&left_bytes) != ImageFormat::Unknown
        || detect_format_bytes(&right_bytes) != ImageFormat::Unknown;

    let mut out = Vec::new();
    if is_img || is_binary_bytes(&left_bytes) || is_binary_bytes(&right_bytes) {
        if is_img && opts.color {
            if let Some(ks) = ksess.as_deref_mut() {
                if let Some((summary, rows)) =
                    ks.render_image_diff(&left_bytes, &right_bytes, new_path, opts.width, opts.dark, theme)
                {
                    render_file_header(
                        &HeaderInfo {
                            old_path: Some(old_path),
                            new_path: Some(new_path),
                            status,
                            old_mode,
                            new_mode,
                            similarity: None,
                            binary: true,
                            image: true,
                            smart_badge: None,
                            move_count: 0,
                            added: 0,
                            deleted: 0,
                        },
                        opts,
                        theme,
                        &mut out,
                    );
                    out.push(paint(&format!("  {summary}"), opts.color, Some(theme.fg_muted), None, false, false, true));
                    out.extend(rows);
                    return Ok(format!("{}\n", out.join("\n")));
                }
            }
        }
        let notice = if is_added {
            format!("Binary file added ({})", format_bytes(right_bytes.len()))
        } else if is_deleted {
            format!("Binary file deleted ({})", format_bytes(left_bytes.len()))
        } else {
            format!(
                "Binary files differ ({} → {})",
                format_bytes(left_bytes.len()),
                format_bytes(right_bytes.len())
            )
        };
        render_file_header(
            &HeaderInfo {
                old_path: Some(old_path),
                new_path: Some(new_path),
                status,
                old_mode,
                new_mode,
                similarity: None,
                binary: true,
                image: is_img,
                smart_badge: None,
                move_count: 0,
                added: 0,
                deleted: 0,
            },
            opts,
            theme,
            &mut out,
        );
        out.push(paint(&format!("  {notice}"), opts.color, Some(theme.fg_muted), None, false, false, true));
        return Ok(format!("{}\n", out.join("\n")));
    }

    let left_text = String::from_utf8_lossy(&left_bytes);
    let right_text = String::from_utf8_lossy(&right_bytes);
    let (mut left_lines, left_eol) = split_decoded_lines(&left_text);
    let (mut right_lines, right_eol) = split_decoded_lines(&right_text);

    // Structured / Lockfile Smart Diff projection.
    let mut smart_badge: Option<String> = None;
    let mut smart_summary: Option<String> = None;
    let mut disable_syntax = false;
    if opts.smart != SmartMode::Off {
        if let Some(fmt) = detect_structured_format(new_path) {
            let use_smart = opts.smart == SmartMode::Force || fmt.is_lockfile();
            if use_smart {
                if let Some(proj) = project_structured(new_path, &left_text, &right_text) {
                    left_lines = split_decoded_lines(&proj.left_text).0;
                    right_lines = split_decoded_lines(&proj.right_text).0;
                    smart_badge = Some(format!("smart: {}", fmt.label()));
                    if !proj.summary.is_empty() {
                        smart_summary = Some(proj.summary);
                    }
                    disable_syntax = fmt.is_lockfile();
                }
            }
        }
    }

    let diff_opts = DiffOptions {
        ignore_whitespace: opts.ignore_whitespace,
    };
    let hunks = compute_hunks_from_lines(
        &left_lines,
        &right_lines,
        diff_opts,
        Some(EolFlags {
            left: left_eol,
            right: right_eol,
        }),
    );
    let moves = if opts.moves {
        detect_moved_blocks(&left_lines, &right_lines, &hunks, MoveOptions::default())
    } else {
        Vec::new()
    };
    let (added, deleted) = hunk_stats(&hunks);

    render_file_header(
        &HeaderInfo {
            old_path: Some(old_path),
            new_path: Some(new_path),
            status,
            old_mode,
            new_mode,
            similarity: None,
            binary: false,
            image: false,
            smart_badge: smart_badge.as_deref(),
            move_count: moves.len(),
            added,
            deleted,
        },
        opts,
        theme,
        &mut out,
    );
    if let Some(ref summary) = smart_summary {
        out.push(paint(&format!("  {summary}"), opts.color, Some(theme.fg_muted), None, false, false, true));
    }

    if hunks.is_empty() {
        let msg = if let (Some(om), Some(nm)) = (old_mode, new_mode) {
            if om != nm {
                format!("File mode changed: {om} → {nm}")
            } else {
                "No content changes".to_string()
            }
        } else if status == UnifiedFileStatus::Renamed {
            "File renamed without content changes".to_string()
        } else if left_lines.is_empty() && right_lines.is_empty() {
            match status {
                UnifiedFileStatus::Added => "Empty file added".to_string(),
                UnifiedFileStatus::Deleted => "Empty file deleted".to_string(),
                _ => "No changes".to_string(),
            }
        } else {
            "No content changes".to_string()
        };
        out.push(paint(&format!("  {msg}"), opts.color, Some(theme.fg_muted), None, false, false, true));
        return Ok(format!("{}\n", out.join("\n")));
    }

    let min_num = if opts.width < 60 { 2 } else { 3 };
    let num_l = min_num.max(left_lines.len().max(1).to_string().len());
    let num_r = min_num.max(right_lines.len().max(1).to_string().len());

    let folds = if !opts.full && opts.context >= 0 {
        compute_fold_pairs(
            &hunks,
            left_lines.len(),
            right_lines.len(),
            FoldOptions {
                context: opts.context as usize,
                min_lines: 3,
            },
        )
    } else {
        Vec::new()
    };

    if folds.is_empty() {
        render_section(
            &SectionData {
                left_lines: &left_lines,
                right_lines: &right_lines,
                left_start: 1,
                right_start: 1,
                left_eol,
                right_eol,
                hunks,
                moves,
                left_moved: Vec::new(),
                right_moved: Vec::new(),
                filename: Some(new_path),
                disable_syntax,
                num_l,
                num_r,
            },
            opts,
            theme,
            ksess,
            &mut out,
        );
    } else {
        let (mut cur_l, mut cur_r) = (1usize, 1usize);
        for fold in &folds {
            let seg_l_end = fold.left.start.saturating_sub(1);
            let seg_r_end = fold.right.start.saturating_sub(1);
            if seg_l_end >= cur_l || seg_r_end >= cur_r {
                let ls = if seg_l_end >= cur_l {
                    &left_lines[cur_l - 1..seg_l_end]
                } else {
                    &[]
                };
                let rs = if seg_r_end >= cur_r {
                    &right_lines[cur_r - 1..seg_r_end]
                } else {
                    &[]
                };
                let sh = compute_hunks_from_lines(ls, rs, diff_opts, Some(EolFlags::default()));
                let (sm, slm, srm) = slice_moves_for_section(&moves, cur_l, seg_l_end, cur_r, seg_r_end);
                render_section(
                    &SectionData {
                        left_lines: ls,
                        right_lines: rs,
                        left_start: cur_l,
                        right_start: cur_r,
                        left_eol: true,
                        right_eol: true,
                        hunks: sh,
                        moves: sm,
                        left_moved: slm,
                        right_moved: srm,
                        filename: Some(new_path),
                        disable_syntax,
                        num_l,
                        num_r,
                    },
                    opts,
                    theme,
                    ksess.as_deref_mut(),
                    &mut out,
                );
            }
            let plural = if fold.count == 1 { "line" } else { "lines" };
            render_separator(
                &format!(
                    "··· {} unchanged {plural} (L{}–{} / R{}–{}) ···",
                    fold.count, fold.left.start, fold.left.end, fold.right.start, fold.right.end
                ),
                opts,
                theme,
                &mut out,
            );
            cur_l = fold.left.end + 1;
            cur_r = fold.right.end + 1;
        }
        if cur_l <= left_lines.len() || cur_r <= right_lines.len() {
            let ls = if cur_l <= left_lines.len() {
                &left_lines[cur_l - 1..]
            } else {
                &[]
            };
            let rs = if cur_r <= right_lines.len() {
                &right_lines[cur_r - 1..]
            } else {
                &[]
            };
            let sh = compute_hunks_from_lines(
                ls,
                rs,
                diff_opts,
                Some(EolFlags {
                    left: left_eol,
                    right: right_eol,
                }),
            );
            let (sm, slm, srm) = slice_moves_for_section(
                &moves,
                cur_l,
                left_lines.len(),
                cur_r,
                right_lines.len(),
            );
            render_section(
                &SectionData {
                    left_lines: ls,
                    right_lines: rs,
                    left_start: cur_l,
                    right_start: cur_r,
                    left_eol,
                    right_eol,
                    hunks: sh,
                    moves: sm,
                    left_moved: slm,
                    right_moved: srm,
                    filename: Some(new_path),
                    disable_syntax,
                    num_l,
                    num_r,
                },
                opts,
                theme,
                ksess,
                &mut out,
            );
        }
    }

    Ok(format!("{}\n", out.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use diffbandit_diff::strip_ansi;

    #[test]
    fn parses_pager_and_ext_diff_args() {
        let args: Vec<String> = [
            "--light", "--width=96", "--no-syntax", "--kitty", "--smart", "--no-moves",
            "--tab-width=2", "--paging=never", "--side-by-side", "-b",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let o = parse_pager_args(PagerMode::Pager, &args).unwrap();
        assert!(!o.dark);
        assert_eq!(o.width, 96);
        assert!(!o.syntax);
        assert_eq!(o.renderer, RendererMode::Kitty);
        assert_eq!(o.smart, SmartMode::Force);
        assert!(!o.moves);
        assert_eq!(o.tab_width, 2);
        assert!(o.ignore_whitespace);
    }

    #[test]
    fn prefers_lazygit_tty_over_intermediate_child_tty() {
        let selected = select_ancestor_tty(
            None,
            Some("/dev/ttys015".to_string()),
            Some("/dev/ttys014".to_string()),
        );
        assert_eq!(selected.as_deref(), Some("/dev/ttys014"));
    }

    #[test]
    fn renders_unified_cells_and_kitty_ribbons_with_moved_blocks() {
        let diff = concat!(
            "diff --git a/demo.rs b/demo.rs\n",
            "--- a/demo.rs\n",
            "+++ b/demo.rs\n",
            "@@ -1,7 +1,7 @@\n",
            "-fn helper(x: i32) -> i32 {\n",
            "-    let y = x * 2;\n",
            "-    y + 1\n",
            "-}\n",
            " const A: i32 = 1;\n",
            " const B: i32 = 2;\n",
            " const C: i32 = 3;\n",
            "+fn helper(x: i32) -> i32 {\n",
            "+    let y = x * 2;\n",
            "+    y + 1\n",
            "+}\n",
        );
        let blocks = parse_unified_diff(diff);
        let theme = Theme::dark();
        let opts = PagerOptions {
            width: 100,
            color: true,
            renderer: RendererMode::Kitty,
            ..PagerOptions::default()
        };
        let mut ks = KittyPagerSession::for_test(CellSize::new(10, 20));
        let out = render_blocks(&blocks, &opts, &theme, Some(&mut ks));
        assert!(strip_ansi(&out).contains("[1 moved]"));
        assert!(out.contains('\u{10EEEE}'));
        assert!(!out.contains("\x1b_G"));
        assert!(!ks.wire_parts.is_empty());
        assert!(ks.wire_parts.concat().contains("\x1b_Ga=T,U=1,f=32"));
    }

    #[test]
    fn renders_lockfile_smart_diff_and_bmp_image_diff() {
        let dir = std::env::temp_dir().join(format!("db-pager-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let l_lock = dir.join("old.lock");
        let r_lock = dir.join("new.lock");
        std::fs::write(&l_lock, "[[package]]\nname = \"serde\"\nversion = \"1.0.200\"\nchecksum = \"aaa\"\n").unwrap();
        std::fs::write(&r_lock, "[[package]]\nname = \"serde\"\nversion = \"1.0.210\"\nchecksum = \"bbb\"\n").unwrap();

        let opts = PagerOptions {
            width: 100,
            color: true,
            renderer: RendererMode::Cells,
            ..PagerOptions::default()
        };
        let theme = Theme::dark();
        let pos = vec![
            "Cargo.lock".to_string(),
            l_lock.to_string_lossy().to_string(),
            "111".to_string(),
            "100644".to_string(),
            r_lock.to_string_lossy().to_string(),
            "222".to_string(),
            "100644".to_string(),
        ];
        let out = render_ext_diff(&pos, &opts, &theme, None).unwrap();
        let plain = strip_ansi(&out);
        assert!(plain.contains("[smart: Cargo.lock]"));
        assert!(plain.contains("1.0.200") && plain.contains("1.0.210"));
        assert!(!plain.contains("checksum"));

        // 1x1 BMP visual image diff in Kitty mode
        let make_bmp = |r: u8, g: u8, b: u8| -> Vec<u8> {
            let mut v = vec![
                b'B', b'M', 58, 0, 0, 0, 0, 0, 0, 0, 54, 0, 0, 0,
                40, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0,
                1, 0, 24, 0, 0, 0, 0, 0, 4, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ];
            v.extend_from_slice(&[b, g, r, 0]);
            v
        };
        let l_img = dir.join("old.bmp");
        let r_img = dir.join("new.bmp");
        std::fs::write(&l_img, make_bmp(255, 0, 0)).unwrap();
        std::fs::write(&r_img, make_bmp(0, 255, 0)).unwrap();
        let mut ks = KittyPagerSession::for_test(CellSize::new(10, 20));
        let img_pos = vec![
            "icon.bmp".to_string(),
            l_img.to_string_lossy().to_string(),
            "111".to_string(),
            "100644".to_string(),
            r_img.to_string_lossy().to_string(),
            "222".to_string(),
            "100644".to_string(),
        ];
        let img_out = render_ext_diff(&img_pos, &opts, &theme, Some(&mut ks)).unwrap();
        assert!(strip_ansi(&img_out).contains("Image diff: 1×1 → 1×1"));
        assert!(img_out.contains('\u{10EEEE}'));
        assert!(ks.wire_parts.concat().contains("\x1b_Ga=T,U=1,f=32"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
