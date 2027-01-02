//! Interactive Visual Image Diff view for `diffbandit-tui` (Kitty Graphics).
//!
//! Mirrors `diffbandit.nvim`'s 5 comparison modes (Side-by-Side, Swipe Curtain,
//! Onion Skin & Flicker, Perceptual Pixel Diff with navigable Image Hunks, and
//! Difference |A - B| with Gain Boost), transparency backdrop cycling,
//! dimension-mismatch anchors, synchronized zoom/pan, Pixel Loupe, and instant
//! `x` toggle to Hex / XML text view.

use crossterm::event::{KeyCode, KeyEvent};
use diffbandit_gfx::kitty;
use diffbandit_gfx::{
    analyze_image_diff, compose_image_diff_kitty, decode_image_bytes, detect_format_bytes,
    detect_format_path, sample_aligned, CellSize, DecodedImage, ImageAnchor, ImageBackdrop,
    ImageColorspace, ImageComposeSpec, ImageDiffAnalysis, ImageDiffMode, ImageDiffSpec,
    ImageFormat,
};
use diffbandit_vcs::LoadedDiff;

use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

pub const ID_IMAGE_DIFF: u32 = 0x0044_4219;

const GAINS: [f32; 5] = [1.0, 2.0, 4.0, 8.0, 16.0];
const ZOOMS: [f32; 8] = [0.0, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0];
const MAX_IMAGE_PX: u64 = 8_000_000;
const MAX_DECODE_DIM: u32 = 4096;

pub struct ImageDiffState {
    pub active: bool,
    pub user_disabled: bool,
    pub is_svg: bool,
    pub left_img: Option<DecodedImage>,
    pub right_img: Option<DecodedImage>,
    pub diff: Option<ImageDiffAnalysis>,
    pub mode: ImageDiffMode,
    pub split_pos: f32,
    pub swipe_vertical: bool,
    pub onion_alpha: f32,
    pub flicker_side: u8,
    pub heatmap: bool,
    pub threshold: f32,
    pub ignore_aa: bool,
    pub gain_idx: usize,
    pub show_boxes: bool,
    pub backdrop: ImageBackdrop,
    pub anchor: ImageAnchor,
    pub zoom_idx: usize,
    pub pan_x: f32,
    pub pan_y: f32,
    pub active_region: Option<usize>,
    pub show_loupe: bool,
    pub loupe_x: u32,
    pub loupe_y: u32,
    pub last_key: String,
    pub placed_grid: Option<(u32, u32)>,
    pub generation: u64,
}

impl Default for ImageDiffState {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageDiffState {
    pub fn new() -> Self {
        Self {
            active: false,
            user_disabled: false,
            is_svg: false,
            left_img: None,
            right_img: None,
            diff: None,
            mode: ImageDiffMode::SideBySide,
            split_pos: 0.5,
            swipe_vertical: false,
            onion_alpha: 0.5,
            flicker_side: 0,
            heatmap: false,
            threshold: 0.05,
            ignore_aa: true,
            gain_idx: 2, // 4x
            show_boxes: true,
            backdrop: ImageBackdrop::CheckerDark,
            anchor: ImageAnchor::TopLeft,
            zoom_idx: 0,
            pan_x: 0.5,
            pan_y: 0.5,
            active_region: None,
            show_loupe: false,
            loupe_x: 0,
            loupe_y: 0,
            last_key: String::new(),
            placed_grid: None,
            generation: 0,
        }
    }

    pub fn has_images(&self) -> bool {
        self.left_img.is_some() || self.right_img.is_some()
    }

    pub fn invalidate(&mut self) {
        self.last_key.clear();
    }

    pub fn clear(&mut self) {
        self.active = false;
        self.user_disabled = false;
        self.is_svg = false;
        self.left_img = None;
        self.right_img = None;
        self.diff = None;
        self.active_region = None;
        self.last_key.clear();
        self.placed_grid = None;
    }

    /// Fast header/extension check for whether `loaded` is a raster image
    /// candidate that [`Self::load_from_loaded`] will attempt to decode in
    /// Kitty mode.
    pub fn is_candidate_image(path: &str, loaded: &LoadedDiff) -> bool {
        let hint = detect_format_path(path);
        let l_fmt = loaded
            .left_bytes
            .as_deref()
            .map(detect_format_bytes)
            .unwrap_or(ImageFormat::Unknown);
        let r_fmt = loaded
            .right_bytes
            .as_deref()
            .map(detect_format_bytes)
            .unwrap_or(ImageFormat::Unknown);
        let effective_fmt = if r_fmt != ImageFormat::Unknown {
            r_fmt
        } else if l_fmt != ImageFormat::Unknown {
            l_fmt
        } else {
            hint
        };
        effective_fmt != ImageFormat::Unknown && effective_fmt != ImageFormat::Svg
    }

    pub fn load_from_loaded(&mut self, path: &str, loaded: Option<&LoadedDiff>, use_kitty: bool) {
        self.generation = self.generation.wrapping_add(1);
        self.left_img = None;
        self.right_img = None;
        self.diff = None;
        self.active = false;
        self.user_disabled = false;
        self.is_svg = false;
        self.active_region = None;
        self.zoom_idx = 0;
        self.pan_x = 0.5;
        self.pan_y = 0.5;
        self.show_loupe = false;
        self.flicker_side = 0;
        self.last_key.clear();

        let Some(loaded) = loaded else {
            return;
        };
        let hint = detect_format_path(path);
        let lb = loaded.left_bytes.as_deref();
        let rb = loaded.right_bytes.as_deref();

        let l_fmt = lb.map(detect_format_bytes).unwrap_or(ImageFormat::Unknown);
        let r_fmt = rb.map(detect_format_bytes).unwrap_or(ImageFormat::Unknown);
        let effective_fmt = if r_fmt != ImageFormat::Unknown {
            r_fmt
        } else if l_fmt != ImageFormat::Unknown {
            l_fmt
        } else {
            hint
        };

        if effective_fmt == ImageFormat::Unknown {
            return;
        }
        self.is_svg = effective_fmt == ImageFormat::Svg;

        if !use_kitty {
            return;
        }

        if let Some(bytes) = lb.filter(|b| !b.is_empty()) {
            self.left_img = decode_image_bytes(bytes, effective_fmt, MAX_DECODE_DIM);
        }
        if let Some(bytes) = rb.filter(|b| !b.is_empty()) {
            self.right_img = decode_image_bytes(bytes, effective_fmt, MAX_DECODE_DIM);
        }

        if self.has_images() {
            self.recompute_diff();
            if let Some(ref d) = self.diff {
                self.loupe_x = d.canvas_w / 2;
                self.loupe_y = d.canvas_h / 2;
            }
            self.active = true;
        }
    }

    pub fn recompute_diff(&mut self) {
        if !self.has_images() {
            self.diff = None;
            return;
        }
        let spec = ImageDiffSpec {
            threshold: self.threshold,
            ignore_antialiasing: self.ignore_aa,
            anchor: self.anchor,
            cluster_radius_px: 12,
            max_regions: 64,
        };
        let analysis = analyze_image_diff(self.left_img.as_ref(), self.right_img.as_ref(), &spec);
        if let Some(idx) = self.active_region {
            if idx >= analysis.regions.len() {
                self.active_region = None;
            }
        }
        self.diff = Some(analysis);
        self.invalidate();
    }

    pub fn step_region(&mut self, delta: isize) -> String {
        let Some(ref diff) = self.diff else {
            return "No image diff loaded".to_string();
        };
        if diff.regions.is_empty() {
            return "No visual diff regions found".to_string();
        }
        self.show_boxes = true;
        let len = diff.regions.len();
        let next = match self.active_region {
            None => if delta >= 0 { 0 } else { len - 1 },
            Some(cur) => ((cur as isize + delta).rem_euclid(len as isize)) as usize,
        };
        self.active_region = Some(next);
        let rg = diff.regions[next];
        if ZOOMS[self.zoom_idx] > 0.0 {
            self.pan_x = (rg.x as f32 + rg.w as f32 * 0.5) / diff.canvas_w.max(1) as f32;
            self.pan_y = (rg.y as f32 + rg.h as f32 * 0.5) / diff.canvas_h.max(1) as f32;
        }
        self.invalidate();
        format!(
            "Image Hunk {}/{} — ({},{}) {}x{}px ({} px)",
            next + 1,
            len,
            rg.x,
            rg.y,
            rg.w,
            rg.h,
            rg.changed_pixels
        )
    }

    /// Handle image-diff keys. Returns `Some(status_message)` when consumed.
    pub fn handle_key(&mut self, key: KeyEvent, in_sidebar: bool) -> Option<String> {
        if !self.active {
            if self.has_images() && matches!(key.code, KeyCode::Char('x')) {
                self.active = true;
                self.user_disabled = false;
                self.invalidate();
                return Some("Visual image diff enabled".to_string());
            }
            return None;
        }

        match key.code {
            KeyCode::Char('1') => {
                self.mode = ImageDiffMode::SideBySide;
                self.flicker_side = 0;
                self.invalidate();
                Some("Image mode: Side-by-Side".to_string())
            }
            KeyCode::Char('2') => {
                self.mode = ImageDiffMode::Swipe;
                self.flicker_side = 0;
                self.invalidate();
                Some("Image mode: Swipe Curtain (h/l move, v flip)".to_string())
            }
            KeyCode::Char('3') => {
                self.mode = ImageDiffMode::Onion;
                self.invalidate();
                Some("Image mode: Onion Skin / Flicker (h/l blend, b flip)".to_string())
            }
            KeyCode::Char('4') => {
                self.mode = ImageDiffMode::Diff;
                self.flicker_side = 0;
                self.invalidate();
                Some("Image mode: Perceptual Pixel Diff ({/} threshold, d heatmap, ]c/[c regions)".to_string())
            }
            KeyCode::Char('5') => {
                self.mode = ImageDiffMode::Subtract;
                self.flicker_side = 0;
                self.invalidate();
                Some(format!("Image mode: |A - B| Gain {}x (G cycle)", GAINS[self.gain_idx] as u32))
            }
            KeyCode::Char('m') => {
                self.mode = self.mode.next();
                self.invalidate();
                Some(format!("Image mode: {}", self.mode.label()))
            }
            KeyCode::Char('M') => {
                self.mode = self.mode.prev();
                self.invalidate();
                Some(format!("Image mode: {}", self.mode.label()))
            }
            KeyCode::Char('x') => {
                self.active = false;
                self.user_disabled = true;
                self.invalidate();
                Some(if self.is_svg {
                    "Switched to SVG XML text diff (press x for Visual)".to_string()
                } else {
                    "Switched to binary view (press x for Visual)".to_string()
                })
            }
            KeyCode::Char('h') | KeyCode::Left => {
                self.move_horiz(-1.0, false);
                Some(self.motion_status())
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.move_horiz(1.0, false);
                Some(self.motion_status())
            }
            KeyCode::Char('H') if !in_sidebar => {
                self.move_horiz(-1.0, true);
                Some(self.motion_status())
            }
            KeyCode::Char('L') if !in_sidebar => {
                self.move_horiz(1.0, true);
                Some(self.motion_status())
            }
            KeyCode::Char('j') | KeyCode::Down if !in_sidebar => {
                self.move_vert(1.0, false);
                Some(self.motion_status())
            }
            KeyCode::Char('k') | KeyCode::Up if !in_sidebar => {
                self.move_vert(-1.0, false);
                Some(self.motion_status())
            }
            KeyCode::Char('c') => {
                self.split_pos = 0.5;
                self.onion_alpha = 0.5;
                self.flicker_side = 0;
                self.invalidate();
                Some("Reset slider to 50%".to_string())
            }
            KeyCode::Char('v') => {
                self.mode = ImageDiffMode::Swipe;
                self.swipe_vertical = !self.swipe_vertical;
                self.invalidate();
                Some(if self.swipe_vertical {
                    "Swipe Curtain: Horizontal (top/bottom)".to_string()
                } else {
                    "Swipe Curtain: Vertical (left/right)".to_string()
                })
            }
            KeyCode::Char('b') => {
                self.mode = ImageDiffMode::Onion;
                self.flicker_side = if self.flicker_side == 1 { 2 } else { 1 };
                self.invalidate();
                Some(if self.flicker_side == 1 {
                    "Flicker: BEFORE (A)".to_string()
                } else {
                    "Flicker: AFTER (B)".to_string()
                })
            }
            KeyCode::Char('d') => {
                self.mode = ImageDiffMode::Diff;
                self.heatmap = !self.heatmap;
                self.invalidate();
                Some(if self.heatmap {
                    "Pixel Diff: Delta Heatmap".to_string()
                } else {
                    "Pixel Diff: Semantic Mask".to_string()
                })
            }
            KeyCode::Char('A') => {
                self.ignore_aa = !self.ignore_aa;
                self.active_region = None;
                self.recompute_diff();
                Some(format!("Anti-aliasing suppression: {}", if self.ignore_aa { "on" } else { "off" }))
            }
            KeyCode::Char('{') => {
                self.threshold = ((self.threshold - 0.02) * 100.0).round().clamp(0.0, 50.0) / 100.0;
                self.active_region = None;
                self.recompute_diff();
                Some(format!("Pixel diff threshold: {:.0}%", self.threshold * 100.0))
            }
            KeyCode::Char('}') => {
                self.threshold = ((self.threshold + 0.02) * 100.0).round().clamp(0.0, 50.0) / 100.0;
                self.active_region = None;
                self.recompute_diff();
                Some(format!("Pixel diff threshold: {:.0}%", self.threshold * 100.0))
            }
            KeyCode::Char('G') => {
                self.mode = ImageDiffMode::Subtract;
                self.gain_idx = (self.gain_idx + 1) % GAINS.len();
                self.invalidate();
                Some(format!("|A - B| Gain: {}x", GAINS[self.gain_idx] as u32))
            }
            KeyCode::Char('o') => {
                self.show_boxes = !self.show_boxes;
                self.invalidate();
                Some(format!("Diff region boxes: {}", if self.show_boxes { "on" } else { "off" }))
            }
            KeyCode::Char('K') => {
                self.backdrop = self.backdrop.next();
                self.invalidate();
                Some(format!("Backdrop: {}", self.backdrop.label()))
            }
            KeyCode::Char('a') if !in_sidebar => {
                self.anchor = self.anchor.next();
                self.active_region = None;
                self.recompute_diff();
                Some(format!("Dimension anchor: {}", self.anchor.label()))
            }
            KeyCode::Char('i') => {
                self.show_loupe = !self.show_loupe;
                self.invalidate();
                Some(if self.show_loupe {
                    "Pixel Loupe ON (h/j/k/l move crosshair)".to_string()
                } else {
                    "Pixel Loupe OFF".to_string()
                })
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                self.zoom_idx = (self.zoom_idx + 1).min(ZOOMS.len() - 1);
                self.invalidate();
                Some(self.zoom_status())
            }
            KeyCode::Char('-') => {
                self.zoom_idx = self.zoom_idx.saturating_sub(1);
                if self.zoom_idx == 0 {
                    self.pan_x = 0.5;
                    self.pan_y = 0.5;
                }
                self.invalidate();
                Some(self.zoom_status())
            }
            KeyCode::Char('0') => {
                self.zoom_idx = 0;
                self.pan_x = 0.5;
                self.pan_y = 0.5;
                self.invalidate();
                Some("Zoom: Fit".to_string())
            }
            _ => None,
        }
    }

    fn move_horiz(&mut self, dir: f32, coarse: bool) {
        if self.show_loupe {
            if let Some(ref d) = self.diff {
                let step = if coarse { 16i32 } else { 1i32 };
                self.loupe_x = (self.loupe_x as i32 + (dir as i32) * step)
                    .clamp(0, d.canvas_w.saturating_sub(1) as i32) as u32;
                self.invalidate();
            }
            return;
        }
        let step = if coarse { 0.15 } else { 0.05 };
        if self.mode == ImageDiffMode::Swipe {
            self.split_pos = (self.split_pos + dir * step).clamp(0.0, 1.0);
        } else if self.mode == ImageDiffMode::Onion {
            self.flicker_side = 0;
            self.onion_alpha = (self.onion_alpha + dir * step).clamp(0.0, 1.0);
        } else if ZOOMS[self.zoom_idx] > 0.0 {
            self.pan_x = (self.pan_x + dir * step).clamp(0.0, 1.0);
        }
        self.invalidate();
    }

    fn move_vert(&mut self, dir: f32, coarse: bool) {
        if self.show_loupe {
            if let Some(ref d) = self.diff {
                let step = if coarse { 16i32 } else { 1i32 };
                self.loupe_y = (self.loupe_y as i32 + (dir as i32) * step)
                    .clamp(0, d.canvas_h.saturating_sub(1) as i32) as u32;
                self.invalidate();
            }
            return;
        }
        let step = if coarse { 0.15 } else { 0.05 };
        if self.mode == ImageDiffMode::Swipe && self.swipe_vertical {
            self.split_pos = (self.split_pos + dir * step).clamp(0.0, 1.0);
        } else if ZOOMS[self.zoom_idx] > 0.0 {
            self.pan_y = (self.pan_y + dir * step).clamp(0.0, 1.0);
        }
        self.invalidate();
    }

    fn motion_status(&self) -> String {
        match self.mode {
            ImageDiffMode::Swipe => format!("Curtain: {:.0}%", self.split_pos * 100.0),
            ImageDiffMode::Onion => format!("Onion blend: {:.0}%", self.onion_alpha * 100.0),
            _ => format!("Pan ({:.0}%, {:.0}%)", self.pan_x * 100.0, self.pan_y * 100.0),
        }
    }

    fn zoom_status(&self) -> String {
        let z = ZOOMS[self.zoom_idx];
        if z <= 0.0 {
            "Zoom: Fit".to_string()
        } else {
            format!("Zoom: {:.0}%", z * 100.0)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        screen: &mut Screen,
        area: Rect,
        cell: CellSize,
        colorspace: ImageColorspace,
        theme: &Theme,
        in_tmux: bool,
        kitty_prefix: &mut String,
    ) {
        if area.w < 4 || area.h < 2 {
            return;
        }
        let hud_h = if area.h >= 8 { 2u16 } else if area.h >= 5 { 1u16 } else { 0u16 };
        let img_h = area.h.saturating_sub(hud_h).min((kitty::MAX_INDEX + 1) as u16);
        let img_w = area.w.min((kitty::MAX_INDEX + 1) as u16);
        let img_rect = Rect::new(area.x, area.y, img_w, img_h);

        let mut cw = cell.w.max(1);
        let mut ch = cell.h.max(1);
        let px_area = (img_w as u64) * (cw as u64) * (img_h as u64) * (ch as u64);
        if px_area > MAX_IMAGE_PX {
            let scale = (MAX_IMAGE_PX as f64 / px_area as f64).sqrt();
            cw = ((cw as f64 * scale).floor() as u32).max(1);
            ch = ((ch as f64 * scale).floor() as u32).max(1);
        }

        let spec = ImageComposeSpec {
            cols: img_w as u32,
            rows: img_h as u32,
            cell_w: cw,
            cell_h: ch,
            mode: self.mode,
            split_pos: self.split_pos,
            swipe_vertical: self.swipe_vertical,
            flicker_side: self.flicker_side,
            heatmap: self.heatmap,
            backdrop: self.backdrop,
            onion_alpha: self.onion_alpha,
            subtract_gain: GAINS[self.gain_idx],
            anchor: self.anchor,
            show_boxes: self.show_boxes,
            show_loupe: self.show_loupe,
            display_p3: colorspace == ImageColorspace::DisplayP3,
            zoom: ZOOMS[self.zoom_idx],
            pan_x: self.pan_x,
            pan_y: self.pan_y,
            active_region: self.active_region,
            loupe_x: self.loupe_x,
            loupe_y: self.loupe_y,
            theme_bg: theme.bg,
            transparent_bg: theme.transparent,
            divider_color: theme.border,
            add_color: theme.ok,
            delete_color: theme.accent,
            change_color: diffbandit_gfx::Rgb::new(244, 63, 148),
            active_box_color: theme.warn,
            inactive_box_color: theme.error,
            loupe_color: theme.warn,
        };

        let key = format!(
            "{}|{}x{}|{}x{}|{:?}|{:.3}|{}|{}|{}|{:?}|{:.2}|{}|{:?}|{}|{}|{},{}|{}|{:.2},{:.2}|{:?}|{:.3}|{}|{}",
            self.generation,
            img_w,
            img_h,
            cw,
            ch,
            self.mode,
            self.split_pos,
            self.swipe_vertical,
            self.flicker_side,
            self.heatmap,
            self.backdrop,
            self.onion_alpha,
            self.gain_idx,
            self.anchor,
            self.show_boxes,
            self.show_loupe,
            self.loupe_x,
            self.loupe_y,
            self.zoom_idx,
            self.pan_x,
            self.pan_y,
            self.active_region,
            self.threshold,
            self.ignore_aa,
            theme.transparent,
        );

        if key != self.last_key {
            let grid = (img_w as u32, img_h as u32);
            if self.placed_grid.is_some_and(|g| g != grid) {
                let del = kitty::delete(ID_IMAGE_DIFF);
                if in_tmux {
                    kitty_prefix.push_str(&kitty::wrap_tmux_passthrough(&del));
                } else {
                    kitty_prefix.push_str(&del);
                }
            }
            let (wire, _, _) = compose_image_diff_kitty(
                self.left_img.as_ref(),
                self.right_img.as_ref(),
                self.diff.as_ref(),
                &spec,
                ID_IMAGE_DIFF,
                true,
                in_tmux,
            );
            kitty_prefix.push_str(&wire);
            self.placed_grid = Some(grid);
            self.last_key = key;
        }

        screen.put_kitty_placeholders(img_rect, ID_IMAGE_DIFF, theme.surface_bg());

        // Render compact 1-2 row Telemetry & Mode HUD at bottom of diff area
        if hud_h >= 1 {
            let hud_y = area.y + img_h;
            let hud_style = Style::default().fg(theme.fg_muted).bg(theme.bg_alt);
            let act_style = Style::default().fg(theme.bg).bg(theme.accent).bold();
            let hi_style = Style::default().fg(theme.accent).bg(theme.bg_alt).bold();
            screen.fill_rect(Rect::new(area.x, hud_y, area.w, hud_h), hud_style);

            let mut x = area.x + 1;
            let max_x = area.x + area.w;
            for (idx, m) in [
                ImageDiffMode::SideBySide,
                ImageDiffMode::Swipe,
                ImageDiffMode::Onion,
                ImageDiffMode::Diff,
                ImageDiffMode::Subtract,
            ]
            .iter()
            .enumerate()
            {
                let lbl = if *m == self.mode {
                    format!("[{}:{}]", idx + 1, m.label())
                } else {
                    format!(" {}:{} ", idx + 1, m.label())
                };
                let w = lbl.chars().count() as u16;
                if x + w <= max_x {
                    screen.put_str(x, hud_y, w, &lbl, if *m == self.mode { act_style } else { hud_style });
                    x += w + 1;
                }
            }
            let stat = if let Some(ref d) = self.diff {
                let psnr = if self.left_img.is_none() || self.right_img.is_none() {
                    "--".to_string()
                } else if d.psnr < 0.0 {
                    "inf".to_string()
                } else {
                    format!("{:.1}dB", d.psnr)
                };
                let dim = if d.size_mismatch { " [dim!]" } else { "" };
                let z = ZOOMS[self.zoom_idx];
                let ztxt = if z <= 0.0 {
                    "Fit".to_string()
                } else {
                    format!("{:.0}%", z * 100.0)
                };
                format!(
                    "| {}px ({:.2}%) PSNR {}{} | {} | K:{} | x:{}",
                    d.changed_pixels,
                    d.changed_ratio * 100.0,
                    psnr,
                    dim,
                    ztxt,
                    self.backdrop.label(),
                    if self.is_svg { "xml" } else { "hex" }
                )
            } else {
                String::new()
            };
            if x < max_x {
                screen.put_str(x, hud_y, max_x - x, &stat, hi_style);
            }

            if hud_h >= 2 {
                let y2 = hud_y + 1;
                let nreg = self.diff.as_ref().map_or(0, |d| d.regions.len());
                let mut line2 = match self.mode {
                    ImageDiffMode::Swipe => format!(
                        " Curtain {:.0}% ({})  h/l move  v flip  c 50%",
                        self.split_pos * 100.0,
                        if self.swipe_vertical { "horiz" } else { "vert" }
                    ),
                    ImageDiffMode::Onion => {
                        let lbl = match self.flicker_side {
                            1 => "BLINK:BEFORE".to_string(),
                            2 => "BLINK:AFTER".to_string(),
                            _ => format!("Blend {:.0}%", self.onion_alpha * 100.0),
                        };
                        format!(" Onion {}  h/l blend  b flip  c 50%", lbl)
                    }
                    ImageDiffMode::Diff => format!(
                        " Thresh {:.0}% ({{/}})  d:{}  A:aa-{}  ]c/[c regions({})",
                        self.threshold * 100.0,
                        if self.heatmap { "heatmap" } else { "mask" },
                        if self.ignore_aa { "on" } else { "off" },
                        nreg
                    ),
                    ImageDiffMode::Subtract => format!(
                        " |A-B| Gain {}x (G cycle)  a:{}  o:boxes-{}",
                        GAINS[self.gain_idx] as u32,
                        self.anchor.label(),
                        if self.show_boxes { "on" } else { "off" }
                    ),
                    ImageDiffMode::SideBySide => format!(
                        " Side-by-Side  a:{}  o:boxes-{}  ]c/[c regions({})  +/- zoom  i loupe",
                        self.anchor.label(),
                        if self.show_boxes { "on" } else { "off" },
                        nreg
                    ),
                };
                if self.show_loupe {
                    if let Some(ref d) = self.diff {
                        let (p1, _) = sample_aligned(
                            self.left_img.as_ref(),
                            self.loupe_x as i32,
                            self.loupe_y as i32,
                            d.canvas_w as i32,
                            d.canvas_h as i32,
                            self.anchor,
                        );
                        let (p2, _) = sample_aligned(
                            self.right_img.as_ref(),
                            self.loupe_x as i32,
                            self.loupe_y as i32,
                            d.canvas_w as i32,
                            d.canvas_h as i32,
                            self.anchor,
                        );
                        line2.push_str(&format!(
                            " | ({},{}) #{:02X}{:02X}{:02X}{:02X}->#{:02X}{:02X}{:02X}{:02X}",
                            self.loupe_x,
                            self.loupe_y,
                            p1[0], p1[1], p1[2], p1[3],
                            p2[0], p2[1], p2[2], p2[3]
                        ));
                    }
                }
                screen.put_str(area.x, y2, area.w, &line2, hud_style);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;
    use diffbandit_gfx::raster::RgbaImage;
    use diffbandit_gfx::zlib::encode_png;

    fn make_png(w: u32, h: u32, base: [u8; 4], patch: Option<(u32, u32, u32, u32, [u8; 4])>) -> Vec<u8> {
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let mut c = base;
                if let Some((px, py, pw, ph, pc)) = patch {
                    if x >= px && x < px + pw && y >= py && y < py + ph {
                        c = pc;
                    }
                }
                let o = ((y * w + x) * 4) as usize;
                pixels[o..o + 4].copy_from_slice(&c);
            }
        }
        encode_png(&RgbaImage {
            width: w,
            height: h,
            pixels,
        })
    }

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    #[test]
    fn image_view_modes_keys_and_kitty_render() {
        let left = make_png(64, 48, [30, 40, 60, 255], None);
        let right = make_png(64, 48, [30, 40, 60, 255], Some((8, 8, 16, 12, [240, 50, 90, 255])));
        let loaded = LoadedDiff {
            left_text: "[binary]\n".to_string(),
            right_text: "[binary]\n".to_string(),
            left_label: "HEAD card.png".to_string(),
            right_label: "worktree card.png".to_string(),
            editable_path: None,
            is_binary: true,
            left_bytes: Some(left),
            right_bytes: Some(right),
        };

        let mut st = ImageDiffState::new();
        st.load_from_loaded("assets/card.png", Some(&loaded), true);
        assert!(st.active);
        assert!(!st.is_svg);
        assert!(st.has_images());
        let d = st.diff.as_ref().expect("diff computed");
        assert!(d.changed_pixels >= 150);
        assert!(!d.regions.is_empty());

        // Switching modes 1..=5 works even while focus is in Sidebar.
        assert!(st.handle_key(key('2'), true).is_some());
        assert_eq!(st.mode, ImageDiffMode::Swipe);
        assert!(st.handle_key(key('l'), true).is_some());
        assert!(st.split_pos > 0.5);
        assert!(st.handle_key(key('v'), true).is_some());
        assert!(st.swipe_vertical);
        let after_v = st.split_pos;
        assert!(st.handle_key(key('l'), true).is_some());
        assert!(st.split_pos > after_v, "h/l must move curtain even when flipped to horizontal");
        assert!(st.handle_key(key('h'), true).is_some());
        assert!((st.split_pos - after_v).abs() < 1e-5);
        assert!(st.handle_key(key('3'), true).is_some());
        assert_eq!(st.mode, ImageDiffMode::Onion);
        assert!(st.handle_key(key('b'), true).is_some());
        assert_eq!(st.flicker_side, 1);
        assert!(st.handle_key(key('4'), true).is_some());
        assert_eq!(st.mode, ImageDiffMode::Diff);
        assert!(st.handle_key(key('d'), true).is_some());
        assert!(st.heatmap);
        assert!(st.handle_key(key('5'), true).is_some());
        assert_eq!(st.mode, ImageDiffMode::Subtract);
        assert!(st.handle_key(key('G'), true).is_some());
        assert!(st.handle_key(key('K'), true).is_some());
        assert!(st.handle_key(key('i'), true).is_some());
        assert!(st.show_loupe);

        // Region stepping & zoom
        let msg = st.step_region(1);
        assert!(msg.contains("Image Hunk 1/"));
        assert!(st.handle_key(key('+'), false).is_some());
        assert_eq!(st.zoom_idx, 1);
        assert!(st.handle_key(key('0'), false).is_some());
        assert_eq!(st.zoom_idx, 0);

        // Render emits Kitty U=1 virtual transmission + HUD
        let mut screen = Screen::new(80, 24);
        let theme = Theme::dark();
        let mut wire = String::new();
        st.render(
            &mut screen,
            Rect::new(0, 0, 80, 24),
            CellSize::new(8, 16),
            ImageColorspace::Srgb,
            &theme,
            false,
            &mut wire,
        );
        assert!(wire.contains("U=1"), "expected Kitty Unicode placeholder wire sequence");
        assert!(st.placed_grid.is_some());

        // Toggle x disables and re-enables visual view
        assert!(st.handle_key(key('x'), true).is_some());
        assert!(!st.active);
        assert!(st.handle_key(key('x'), true).is_some());
        assert!(st.active);
    }
}
