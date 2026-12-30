//! Non-Kitty terminal cell rendering helpers shared by 2-way diff and 3-way
//! merge views:
//! - [`paint_cell_connector`] renders a [`CellConnectorFrame`] (solid change
//!   corridors, directional wedges, native SGR underlines, and vertical rails).
//! - [`paint_cell_minimap`] renders a 2× vertical-resolution Unicode half-block
//!   (`▀`) overview minimap showing hunk marks, viewport thumb, and cursor tick.

use diffbandit_diff::HunkKind;
use diffbandit_gfx::{CellConnectorFrame, MinimapMark, Rgb};

use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

/// Shared fold command action (`za`, `zo`/`zO`, `zc`/`zC`, `zR`, `zM`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldAction {
    Toggle,
    Open,
    Close,
    OpenAll,
    CloseAll,
}

/// Format the fold banner text (matching `diffbandit.nvim`).
pub fn fold_banner_text(count: usize) -> String {
    let noun = if count == 1 { "line" } else { "lines" };
    format!(" ··· {count} unchanged {noun} ···")
}

/// Paint one collapsed fold banner row across `code_rect`. Ignores `hscroll`
/// so the summary stays readable even when horizontally scrolled.
pub fn paint_fold_code_row(
    screen: &mut Screen,
    code_rect: Rect,
    y: u16,
    count: usize,
    is_cursor: bool,
    theme: &Theme,
) {
    let bg = if is_cursor {
        theme.fold_bg.mix(theme.fg, 0.10)
    } else {
        theme.fold_bg
    };
    let fg = if is_cursor { theme.fg } else { theme.fold_fg };
    let mut st = Style::default().fg(fg).bg(bg).italic();
    if is_cursor {
        st = st.bold();
    }
    screen.fill_rect(Rect::new(code_rect.x, y, code_rect.w, 1), st);
    let label = fold_banner_text(count);
    screen.put_str(code_rect.x, y, code_rect.w, &label, st);
}

/// Paint one collapsed fold line-number gutter cell (`···`).
pub fn paint_fold_num_cell(
    screen: &mut Screen,
    num_rect: Rect,
    y: u16,
    is_cursor: bool,
    theme: &Theme,
) {
    let bg = if is_cursor {
        theme.fold_bg.mix(theme.fg, 0.10)
    } else {
        theme.fold_bg
    };
    let mut st = Style::default()
        .fg(if is_cursor {
            theme.warn
        } else {
            theme.fold_fg
        })
        .bg(bg);
    if is_cursor {
        st = st.bold();
    }
    let digits = (num_rect.w as usize).saturating_sub(2).max(1);
    let glyph = if digits >= 3 {
        "···"
    } else if digits == 2 {
        "··"
    } else {
        "·"
    };
    let text = format!(" {glyph:^digits$} ");
    screen.put_str(num_rect.x, y, num_rect.w, &text, st);
}

#[inline]
fn band_fill(kind: HunkKind, theme: &Theme) -> Rgb {
    match kind {
        HunkKind::Add => theme.ribbons.add.fill,
        HunkKind::Delete => theme.ribbons.delete.fill,
        HunkKind::Change => theme.ribbons.change.fill,
    }
}

#[inline]
fn band_accent(kind: HunkKind, theme: &Theme) -> Rgb {
    match kind {
        HunkKind::Add => theme.ok,
        HunkKind::Delete => theme.error,
        HunkKind::Change => theme.accent,
    }
}

#[inline]
fn insertion_color(kind: HunkKind, theme: &Theme) -> Rgb {
    match kind {
        HunkKind::Add => theme
            .ribbons
            .add
            .insertion
            .unwrap_or(theme.ribbons.add.fill),
        HunkKind::Delete => theme
            .ribbons
            .delete
            .insertion
            .unwrap_or(theme.ribbons.delete.fill),
        HunkKind::Change => theme.ribbons.change.fill,
    }
}

/// Paint a solved [`CellConnectorFrame`] into `gutter`.
///
/// Matches `diffbandit.nvim`'s visual contract:
/// - Solid change corridors fill seamlessly across all gutter columns.
/// - Wedges (`◥ ◤ ◢ ◣` or Powerline cell-fill) use the exact band fill color
///   as foreground over the plain background so their vertical edge merges
///   seamlessly with the adjacent diff band.
/// - Native terminal underlines (`SGR 4;58;2`) + matching `fg` carry
///   horizontal runs across the core (combining over solid bands).
/// - Vertical rails (`│`) combine over solid bands with a gentle contrast lift
///   when crossing a solid corridor so crossing routes remain readable.
pub fn paint_cell_connector(
    screen: &mut Screen,
    gutter: Rect,
    frame: &CellConnectorFrame,
    theme: &Theme,
) {
    if gutter.w == 0 || gutter.h == 0 {
        return;
    }
    let default_bg = theme.surface_bg();
    screen.fill_rect(gutter, Style::default().bg_opt(default_bg));

    let rows = (gutter.h as usize).min(frame.rows);
    let cols = (gutter.w as usize).min(frame.total_width);
    for r in 0..rows {
        let y = gutter.y + r as u16;
        for c in 0..cols {
            let Some(cell) = frame.cell(r, c) else {
                continue;
            };
            let bg = cell.bg_kind.map(|k| band_fill(k, theme)).or(default_bg);
            let mut st = Style::default().bg_opt(bg);
            if let Some(fk) = cell.fg_kind {
                let fg = if cell.glyph == '│' && cell.bg_kind.is_some() {
                    band_fill(fk, theme).mix(band_accent(fk, theme), 0.45)
                } else if cell.glyph == '│' {
                    // Subtle readability lift on 1px rails over dark background
                    // while staying firmly in the same hue family as the band.
                    band_fill(fk, theme).mix(band_accent(fk, theme), 0.20)
                } else {
                    band_fill(fk, theme)
                };
                st = st.fg(fg);
            }
            if let Some(uk) = cell.ul_kind {
                let ul = insertion_color(uk, theme);
                st = st.ul(ul);
                if st.fg.is_none() {
                    st = st.fg(ul);
                }
            }
            if cell.bold {
                st = st.bold();
            }
            screen.set_cell(gutter.x + c as u16, y, cell.glyph.to_string(), st);
        }
    }
}

#[inline]
fn mark_priority(mark: &MinimapMark) -> (bool, u8) {
    let rank = match mark.kind {
        HunkKind::Delete => 1,
        HunkKind::Add => 2,
        HunkKind::Change => 3,
    };
    (mark.active, rank)
}

/// Paint a 2× vertical-resolution Unicode half-block (`▀`) overview minimap
/// showing proportional hunk marks, viewport thumb, and cursor position.
#[allow(clippy::too_many_arguments)]
pub fn paint_cell_minimap(
    screen: &mut Screen,
    rect: Rect,
    marks: &[MinimapMark],
    total_lines: usize,
    topline: usize,
    viewport_rows: usize,
    cursor_line: Option<usize>,
    theme: &Theme,
) {
    if rect.w == 0 || rect.h == 0 {
        return;
    }
    let rows = rect.h as usize;
    let sub_rows = rows * 2;
    let total = total_lines.max(1);
    let vp_start = topline.max(1);
    let vp_end = vp_start.saturating_add(viewport_rows.saturating_sub(1));

    let track_bg = theme.surface_bg_alt();
    let mut sub_colors: Vec<Option<Rgb>> = vec![track_bg; sub_rows];
    for (sr, slot) in sub_colors.iter_mut().enumerate() {
        let line_lo = ((sr * total) / sub_rows + 1).min(total);
        let line_hi = (((sr + 1) * total).saturating_sub(1) / sub_rows + 1)
            .max(line_lo)
            .min(total);
        let in_vp = line_lo <= vp_end && line_hi >= vp_start;
        let is_cursor = cursor_line.is_some_and(|c| c >= line_lo && c <= line_hi);

        let mut best_mark: Option<&MinimapMark> = None;
        for m in marks {
            let m_start = m.start_line.max(1);
            let m_end = m_start.saturating_add(m.line_count.saturating_sub(1));
            if m_start <= line_hi && m_end >= line_lo {
                match best_mark {
                    None => best_mark = Some(m),
                    Some(prev) if mark_priority(m) > mark_priority(prev) => best_mark = Some(m),
                    _ => {}
                }
            }
        }

        *slot = if is_cursor {
            Some(theme.warn)
        } else if let Some(m) = best_mark {
            let fill = band_fill(m.kind, theme);
            let accent = band_accent(m.kind, theme);
            if m.active {
                Some(accent)
            } else {
                Some(fill.mix(accent, 0.55))
            }
        } else if in_vp {
            Some(theme.bg_selected)
        } else {
            track_bg
        };
    }

    for r in 0..rows {
        let y = rect.y + r as u16;
        let top = sub_colors[r * 2];
        let bot = sub_colors[r * 2 + 1];
        for c in 0..rect.w {
            match (top, bot) {
                (t, b) if t == b => {
                    screen.set_cell(rect.x + c, y, " ", Style::default().bg_opt(t));
                }
                (None, Some(b)) => {
                    // Keep transparent track in the cell background (terminals
                    // cannot render transparent foregrounds).
                    screen.set_cell(rect.x + c, y, "▄", Style::default().fg(b));
                }
                (Some(t), b) => {
                    screen.set_cell(rect.x + c, y, "▀", Style::default().fg(t).bg_opt(b));
                }
                (None, None) => unreachable!(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparent_cell_minimap_flips_half_block_for_bottom_only_marks() {
        let mut theme = Theme::dark();
        theme.transparent = true;
        let mut screen = Screen::new(4, 4);
        screen.resize_and_clear(4, 4, theme.surface_bg());

        // 8 total lines across 4 rows (8 sub-rows):
        // viewport covers lines 1..=2 (row 0), mark on line 4 (row 1 bottom half).
        let marks = vec![MinimapMark {
            kind: HunkKind::Add,
            start_line: 4,
            line_count: 1,
            active: true,
        }];
        paint_cell_minimap(
            &mut screen,
            Rect::new(0, 0, 1, 4),
            &marks,
            8,
            1,
            2,
            None,
            &theme,
        );

        // Row 1 has top sub-row (line 3) transparent and bottom sub-row (line 4) colored:
        // must use lower half block `▄` with transparent bg rather than `▀`.
        let cell = screen.cell_at(0, 1).unwrap();
        assert_eq!(cell.glyph, "▄");
        assert_eq!(cell.style.fg, Some(theme.ok));
        assert_eq!(cell.style.bg, None);

        // Unmarked rows below stay completely transparent.
        let empty = screen.cell_at(0, 3).unwrap();
        assert_eq!(empty.glyph, " ");
        assert_eq!(empty.style.bg, None);
    }
}
