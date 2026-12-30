//! Kitty-Graphics-first terminal cell screen compositor.
//!
//! Owns a 2D grid of styled cells that natively supports:
//! - Full 24-bit RGB foreground, background, and colored underlines (`SGR 4;58;2`)
//! - Kitty Unicode placeholder cells (`U+10EEEE` + row/col combining diacritics)
//! - Atomic `DEC 2026` synchronized frame flushes combined with Kitty image
//!   transmissions so scrolling is tear-free.

use std::fmt::Write as FmtWrite;

use diffbandit_gfx::kitty;
use diffbandit_gfx::Rgb;

/// Axis-aligned cell rectangle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    #[inline]
    pub const fn new(x: u16, y: u16, w: u16, h: u16) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub const fn contains(self, col: u16, row: u16) -> bool {
        col >= self.x && col < self.x + self.w && row >= self.y && row < self.y + self.h
    }
}

/// Visual style attributes for one terminal cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub fg: Option<Rgb>,
    pub bg: Option<Rgb>,
    pub ul: Option<Rgb>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
}

impl Style {
    pub const fn fg(mut self, c: Rgb) -> Self {
        self.fg = Some(c);
        self
    }

    pub const fn bg(mut self, c: Rgb) -> Self {
        self.bg = Some(c);
        self
    }

    pub const fn bg_opt(mut self, c: Option<Rgb>) -> Self {
        self.bg = c;
        self
    }

    pub const fn ul(mut self, c: Rgb) -> Self {
        self.ul = Some(c);
        self
    }

    pub const fn bold(mut self) -> Self {
        self.bold = true;
        self
    }

    #[allow(dead_code)]
    pub const fn italic(mut self) -> Self {
        self.italic = true;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    /// Usually a single char, or a 3-codepoint Kitty Unicode placeholder string.
    pub glyph: String,
    pub style: Style,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            glyph: " ".to_string(),
            style: Style::default(),
        }
    }
}

/// Full-screen 2D cell buffer.
pub struct Screen {
    pub width: u16,
    pub height: u16,
    cells: Vec<Cell>,
}

impl Screen {
    pub fn new(width: u16, height: u16) -> Self {
        let len = (width as usize) * (height as usize);
        Self {
            width,
            height,
            cells: vec![Cell::default(); len],
        }
    }

    pub fn resize_and_clear(&mut self, width: u16, height: u16, bg: Option<Rgb>) {
        self.width = width;
        self.height = height;
        let len = (width as usize) * (height as usize);
        self.cells.clear();
        self.cells.resize(
            len,
            Cell {
                glyph: " ".to_string(),
                style: Style::default().bg_opt(bg),
            },
        );
    }

    /// Clear `style.bg` to `None` on every cell whose background matches one of
    /// the theme's surface colors so the terminal's native background shows
    /// through consistently across all views, modals, and Kitty placeholders.
    pub fn apply_transparent_surfaces(&mut self, surfaces: &[Rgb]) {
        for cell in &mut self.cells {
            if let Some(bg) = cell.style.bg {
                if surfaces.contains(&bg) {
                    cell.style.bg = None;
                }
            }
        }
    }

    #[inline]
    pub fn set_cell(&mut self, x: u16, y: u16, glyph: impl Into<String>, style: Style) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        self.cells[idx] = Cell {
            glyph: glyph.into(),
            style,
        };
    }

    pub fn fill_rect(&mut self, rect: Rect, style: Style) {
        for row in rect.y..(rect.y + rect.h).min(self.height) {
            for col in rect.x..(rect.x + rect.w).min(self.width) {
                self.set_cell(col, row, " ", style);
            }
        }
    }

    /// Recolor cells in `rect` at relative row `rel_row` whose background equals
    /// `from_bg` to `to_bg` (preserves glyphs, Kitty placeholders, and active
    /// connector/ribbon fills).
    pub fn recolor_row_bg(
        &mut self,
        rect: Rect,
        rel_row: u16,
        from_bg: Option<Rgb>,
        to_bg: Option<Rgb>,
    ) {
        if rel_row >= rect.h {
            return;
        }
        let y = rect.y + rel_row;
        if y >= self.height {
            return;
        }
        for col in rect.x..(rect.x + rect.w).min(self.width) {
            let idx = (y as usize) * (self.width as usize) + (col as usize);
            if self.cells[idx].style.bg == from_bg {
                self.cells[idx].style.bg = to_bg;
            }
        }
    }

    /// Write a UTF-8 string clipped to `max_cols`, returning columns written.
    pub fn put_str(&mut self, x: u16, y: u16, max_cols: u16, text: &str, style: Style) -> u16 {
        if y >= self.height || max_cols == 0 {
            return 0;
        }
        let mut col = 0u16;
        for ch in text.chars() {
            if col >= max_cols || x + col >= self.width {
                break;
            }
            if ch == '\t' {
                let spaces = 4 - (col % 4);
                for _ in 0..spaces {
                    if col >= max_cols || x + col >= self.width {
                        break;
                    }
                    self.set_cell(x + col, y, " ", style);
                    col += 1;
                }
            } else if !ch.is_control() {
                self.set_cell(x + col, y, ch.to_string(), style);
                col += 1;
            }
        }
        col
    }

    /// Paint a rectangular region of Kitty Graphics Unicode placeholder cells.
    pub fn put_kitty_placeholders(&mut self, rect: Rect, image_id: u32, bg: Option<Rgb>) {
        self.put_kitty_placeholders_at_offset(rect, image_id, 0, bg);
    }

    /// Paint Kitty Graphics Unicode placeholder cells starting at `row_offset`
    /// inside the transmitted virtual image (enables per-row background colors
    /// such as selected-row highlights beneath a single transmitted image).
    pub fn put_kitty_placeholders_at_offset(
        &mut self,
        rect: Rect,
        image_id: u32,
        row_offset: usize,
        bg: Option<Rgb>,
    ) {
        let fg = kitty::id_to_rgb(image_id);
        let style = Style::default().fg(fg).bg_opt(bg);
        for r in 0..rect.h {
            for c in 0..rect.w {
                if let Some(ph) = kitty::placeholder(row_offset + r as usize, c as usize) {
                    self.set_cell(rect.x + c, rect.y + r, ph, style);
                }
            }
        }
    }

    /// Draw a clean single-line Unicode box border.
    pub fn draw_box(&mut self, rect: Rect, title: &str, border_style: Style, title_style: Style) {
        if rect.w < 2 || rect.h < 2 {
            return;
        }
        let x0 = rect.x;
        let x1 = rect.x + rect.w - 1;
        let y0 = rect.y;
        let y1 = rect.y + rect.h - 1;

        self.set_cell(x0, y0, "╭", border_style);
        self.set_cell(x1, y0, "╮", border_style);
        self.set_cell(x0, y1, "╰", border_style);
        self.set_cell(x1, y1, "╯", border_style);
        for x in (x0 + 1)..x1 {
            self.set_cell(x, y0, "─", border_style);
            self.set_cell(x, y1, "─", border_style);
        }
        for y in (y0 + 1)..y1 {
            self.set_cell(x0, y, "│", border_style);
            self.set_cell(x1, y, "│", border_style);
        }
        if !title.is_empty() && rect.w > 4 {
            let label = format!(" {title} ");
            self.put_str(x0 + 2, y0, rect.w - 4, &label, title_style);
        }
    }

    /// Inspect a cell (for headless integration tests).
    #[allow(dead_code)]
    pub fn cell_at(&self, x: u16, y: u16) -> Option<&Cell> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.cells
            .get((y as usize) * (self.width as usize) + (x as usize))
    }

    /// Serialize the entire screen + pending Kitty graphics commands into one
    /// atomic `DEC 2026` synchronized terminal frame.
    pub fn render_ansi(&self, kitty_prefix: &str) -> String {
        let mut out = String::with_capacity(
            kitty_prefix.len() + (self.width as usize) * (self.height as usize) * 8 + 256,
        );
        out.push_str(kitty::SYNC_START);
        out.push_str("\x1b[?25l"); // hide cursor during frame
        out.push_str(kitty_prefix);

        let mut last_style: Option<Style> = None;

        for y in 0..self.height {
            let _ = write!(out, "\x1b[{};1H", y + 1);
            let row_start = (y as usize) * (self.width as usize);
            for x in 0..self.width {
                let cell = &self.cells[row_start + x as usize];
                if last_style != Some(cell.style) {
                    write_sgr(&mut out, cell.style);
                    last_style = Some(cell.style);
                }
                out.push_str(&cell.glyph);
            }
        }

        out.push_str("\x1b[0m");
        out.push_str(kitty::SYNC_END);
        out
    }
}

fn write_sgr(out: &mut String, s: Style) {
    out.push_str("\x1b[0");
    if s.bold {
        out.push_str(";1");
    }
    if s.dim {
        out.push_str(";2");
    }
    if s.italic {
        out.push_str(";3");
    }
    if let Some(ul) = s.ul {
        let _ = write!(out, ";4;58;2;{};{};{}", ul.r, ul.g, ul.b);
    }
    if let Some(fg) = s.fg {
        let _ = write!(out, ";38;2;{};{};{}", fg.r, fg.g, fg.b);
    }
    if let Some(bg) = s.bg {
        let _ = write!(out, ";48;2;{};{};{}", bg.r, bg.g, bg.b);
    }
    out.push('m');
}
