//! Local Diff Review UI: inline comment composer, line comment drawer,
//! review-wide inbox, multi-format export modal (clipboard / file / stdout),
//! and unexported-drafts exit guard.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use diffbandit_vcs::{CodeContextLine, LocalReview, PrDiffSide, ReviewExportFormat};

use crate::pr_review::{compact_snippet, LineThreadBadge};
use crate::pr_view::wrap_lines;
use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

/// What a [`LocalComposerModal`] commits on `Ctrl-S`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalComposerTarget {
    New {
        path: String,
        side: PrDiffSide,
        start_line: Option<usize>,
        line: usize,
        is_suggestion: bool,
        code_context: Vec<CodeContextLine>,
    },
    Edit {
        comment_id: u64,
    },
}

#[derive(Debug, Clone)]
pub struct LocalComposerModal<T = LocalComposerTarget> {
    pub title: String,
    pub subtitle: String,
    pub target: T,
    pub context_lines: Vec<String>,
    pub text: String,
    /// Character index into `self.text` (`0..=self.text.chars().count()`).
    pub cursor: usize,
}

impl<T> LocalComposerModal<T> {
    pub fn new(
        title: String,
        subtitle: String,
        target: T,
        context_lines: Vec<String>,
        text: String,
        cursor: Option<usize>,
    ) -> Self {
        let len = text.chars().count();
        let cursor = cursor.unwrap_or(len).min(len);
        Self {
            title,
            subtitle,
            target,
            context_lines,
            text,
            cursor,
        }
    }

    fn byte_index_of(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }

    fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    pub fn push_char(&mut self, c: char) {
        let idx = self.cursor.min(self.char_len());
        let byte_idx = self.byte_index_of(idx);
        self.text.insert(byte_idx, c);
        self.cursor = idx + 1;
    }

    pub fn push_newline(&mut self) {
        self.push_char('\n');
    }

    pub fn backspace(&mut self) {
        let idx = self.cursor.min(self.char_len());
        if idx == 0 {
            return;
        }
        let start = self.byte_index_of(idx - 1);
        let end = self.byte_index_of(idx);
        self.text.replace_range(start..end, "");
        self.cursor = idx - 1;
    }

    pub fn delete(&mut self) {
        let len = self.char_len();
        let idx = self.cursor.min(len);
        if idx >= len {
            return;
        }
        let start = self.byte_index_of(idx);
        let end = self.byte_index_of(idx + 1);
        self.text.replace_range(start..end, "");
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.char_len());
    }

    fn cursor_line_col(&self) -> (usize, usize) {
        let mut line = 0usize;
        let mut col = 0usize;
        let target = self.cursor.min(self.char_len());
        for (i, ch) in self.text.chars().enumerate() {
            if i == target {
                break;
            }
            if ch == '\n' {
                line += 1;
                col = 0;
            } else {
                col += 1;
            }
        }
        (line, col)
    }

    fn char_index_for_line_col(&self, want_line: usize, want_col: usize) -> usize {
        let mut line = 0usize;
        let mut col = 0usize;
        for (i, ch) in self.text.chars().enumerate() {
            if line == want_line && col == want_col {
                return i;
            }
            if ch == '\n' {
                if line == want_line {
                    return i;
                }
                line += 1;
                col = 0;
            } else {
                col += 1;
            }
        }
        self.char_len()
    }

    pub fn move_up(&mut self) {
        let (line, col) = self.cursor_line_col();
        if line > 0 {
            self.cursor = self.char_index_for_line_col(line - 1, col);
        }
    }

    pub fn move_down(&mut self) {
        let (line, col) = self.cursor_line_col();
        let max_line = self.text.chars().filter(|&c| c == '\n').count();
        if line < max_line {
            self.cursor = self.char_index_for_line_col(line + 1, col);
        }
    }

    pub fn move_home(&mut self) {
        let (line, _) = self.cursor_line_col();
        self.cursor = self.char_index_for_line_col(line, 0);
    }

    pub fn move_end(&mut self) {
        let (line, _) = self.cursor_line_col();
        self.cursor = self.char_index_for_line_col(line, usize::MAX);
    }

    /// Apply an editing or cursor key. Other keys are ignored.
    pub fn handle_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => self.push_newline(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Up => self.move_up(),
            KeyCode::Down => self.move_down(),
            KeyCode::Home => self.move_home(),
            KeyCode::End => self.move_end(),
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => self.push_char(c),
            _ => {}
        }
    }
}

/// Active focus section inside the Export Review modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFocus {
    Format,
    Summary,
    Comments,
    FilePath,
}

/// Active modal for local diff review comments.
#[derive(Debug, Clone)]
pub enum LocalReviewModal {
    Composer(LocalComposerModal),
    Drawer {
        path: String,
        side: PrDiffSide,
        line: usize,
        selected: usize,
        scroll: usize,
    },
    Inbox {
        selected: usize,
        scroll: usize,
    },
    Export {
        focus: ExportFocus,
        selected: usize,
        scroll: usize,
        file_path: String,
    },
    ConfirmExit {
        quit_app: bool,
    },
}

/// Session-scoped local diff review state attached to `App`.
pub struct LocalReviewSession {
    pub review: LocalReview,
    pub export_format: ReviewExportFormat,
    pub default_export_path: Option<String>,
    pub stdout_on_exit: bool,
    pub visual_anchor: Option<(PrDiffSide, usize)>,
    pub modal: Option<LocalReviewModal>,
    pub dirty_since_export: bool,
    pub pending_stdout: Option<String>,
    pub last_inbox_selected: usize,
}

impl LocalReviewSession {
    pub fn new(
        scope_label: impl Into<String>,
        export_format: ReviewExportFormat,
        default_export_path: Option<String>,
        stdout_on_exit: bool,
    ) -> Self {
        Self {
            review: LocalReview::new(scope_label),
            export_format,
            default_export_path,
            stdout_on_exit,
            visual_anchor: None,
            modal: None,
            dirty_since_export: false,
            pending_stdout: None,
            last_inbox_selected: 0,
        }
    }

    pub fn visual_range(&self, side: PrDiffSide, cursor_line: usize) -> Option<(usize, usize)> {
        let (anchor_side, anchor_line) = self.visual_anchor?;
        if anchor_side != side {
            return None;
        }
        Some((anchor_line.min(cursor_line), anchor_line.max(cursor_line)))
    }

    /// Pick the best initial inbox selection matching the active cursor
    /// location (`path`, `side`, `line`), falling back to the nearest comment
    /// in `path` or the last selected inbox item.
    pub fn inbox_index_for(&self, path: Option<&str>, side: PrDiffSide, line: usize) -> usize {
        let comments = &self.review.comments;
        if comments.is_empty() {
            return 0;
        }
        if let Some(p) = path {
            if let Some(idx) = comments
                .iter()
                .position(|c| c.path == p && c.side == side && c.covers_line(line))
            {
                return idx;
            }
            if let Some(idx) = comments
                .iter()
                .position(|c| c.path == p && c.covers_line(line))
            {
                return idx;
            }
            if let Some((idx, _)) = comments
                .iter()
                .enumerate()
                .filter(|(_, c)| c.path == p)
                .min_by_key(|(_, c)| c.line.abs_diff(line))
            {
                return idx;
            }
        }
        self.last_inbox_selected.min(comments.len() - 1)
    }

    pub fn has_unexported_work(&self) -> bool {
        self.dirty_since_export && self.review.has_content()
    }

    pub fn mark_dirty(&mut self) {
        self.dirty_since_export = self.review.has_content();
    }

    pub fn mark_exported(&mut self) {
        self.dirty_since_export = false;
    }

    pub fn resolved_default_path(&self) -> String {
        self.default_export_path
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.export_format.default_filename().to_string())
    }

    /// Compute the Bezier-safe inline gutter/EOL badge for `(path, side, 1-based line)`.
    pub fn badge_for_line(
        &self,
        path: &str,
        side: PrDiffSide,
        line: usize,
    ) -> Option<LineThreadBadge> {
        let mut count = 0usize;
        let mut first = None;
        for c in &self.review.comments {
            if c.path == path && c.side == side && c.line == line {
                count += 1;
                if first.is_none() {
                    first = Some(c);
                }
            }
        }
        let first = first?;
        let tag = if first.is_suggestion {
            "suggestion"
        } else {
            "comment"
        };
        let extra = if count > 1 {
            format!(" (+{})", count - 1)
        } else {
            String::new()
        };
        let range_tag = match first.start_line {
            Some(s) if s < first.line => format!("L{s}-{} ", first.line),
            _ => String::new(),
        };
        let preview = format!(
            "✎ {range_tag}{tag}{extra}: \"{}\"",
            compact_snippet(&first.body, 36)
        );
        Some(LineThreadBadge {
            has_unresolved: false,
            has_staged: true,
            preview,
        })
    }

    pub fn render_modal(&self, screen: &mut Screen, theme: &Theme) {
        let Some(ref modal) = self.modal else {
            return;
        };
        match modal {
            LocalReviewModal::Composer(c) => {
                let action_hint = match c.target {
                    LocalComposerTarget::Edit { .. } => {
                        "Ctrl-S: save edit   Arrows: move cursor   Enter: newline   Esc: cancel"
                    }
                    LocalComposerTarget::New { .. } => {
                        "Ctrl-S: add comment   Arrows: move cursor   Enter: newline   Esc: cancel"
                    }
                };
                render_composer(screen, theme, c, action_hint)
            }
            LocalReviewModal::Drawer {
                path,
                side,
                line,
                selected,
                scroll,
            } => render_drawer(screen, theme, self, path, *side, *line, *selected, *scroll),
            LocalReviewModal::Inbox { selected, scroll } => {
                render_inbox(screen, theme, self, *selected, *scroll)
            }
            LocalReviewModal::Export {
                focus,
                selected,
                scroll,
                file_path,
            } => render_export(screen, theme, self, *focus, *selected, *scroll, file_path),
            LocalReviewModal::ConfirmExit { quit_app } => {
                render_confirm_exit(screen, theme, self, *quit_app)
            }
        }
    }
}

fn centered_rect(screen: &Screen, max_w: u16, max_h: u16) -> Rect {
    let w = max_w.min(screen.width.saturating_sub(4)).max(28);
    let h = max_h.min(screen.height.saturating_sub(4)).max(9);
    let x = (screen.width.saturating_sub(w)) / 2;
    let y = (screen.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

fn side_label(side: PrDiffSide) -> &'static str {
    match side {
        PrDiffSide::Left => "OLD",
        PrDiffSide::Right => "NEW",
    }
}

/// Wrapped editor text with the cursor glyph inserted, and the row that holds the cursor.
fn editor_rows<T>(c: &LocalComposerModal<T>, width: usize) -> (Vec<String>, usize) {
    let cursor = c.byte_index_of(c.cursor);
    let mut text = c.text.clone();
    text.insert(cursor, '█');
    let mut rows = wrap_lines(&text, width);
    if text.ends_with('\n') {
        rows.push(String::new());
    }
    // The text can contain the glyph too, so skip the ones before the cursor.
    let glyphs_before = c.text[..cursor].matches('█').count();
    let cur_row = rows
        .iter()
        .enumerate()
        .flat_map(|(i, row)| row.matches('█').map(move |_| i))
        .nth(glyphs_before)
        .unwrap_or(0);
    (rows, cur_row)
}

pub fn render_composer<T>(
    screen: &mut Screen,
    theme: &Theme,
    c: &LocalComposerModal<T>,
    action_hint: &str,
) {
    let rect = centered_rect(screen, 86, 24);
    let bg = theme.bg_alt;
    screen.fill_rect(rect, Style::default().bg(bg));
    screen.draw_box(
        rect,
        &c.title,
        Style::default().fg(theme.border_focused).bg(bg),
        Style::default().fg(theme.accent).bg(bg).bold(),
    );

    let x = rect.x + 2;
    let inner_w = rect.w.saturating_sub(4);
    let mut y = rect.y + 1;
    let footer_y = rect.y + rect.h - 2;

    screen.put_str(
        x,
        y,
        inner_w,
        &c.subtitle,
        Style::default().fg(theme.fg_muted).bg(bg),
    );
    y += 1;

    if !c.context_lines.is_empty() {
        let max_ctx = 4.min(c.context_lines.len());
        for ctx in c.context_lines.iter().take(max_ctx) {
            if y + 4 >= footer_y {
                break;
            }
            screen.fill_rect(Rect::new(x, y, inner_w, 1), Style::default().bg(theme.bg));
            screen.put_str(
                x + 1,
                y,
                inner_w.saturating_sub(2),
                ctx,
                Style::default().fg(theme.fg_dim).bg(theme.bg),
            );
            y += 1;
        }
        y += 1;
    }

    let ed_h = footer_y.saturating_sub(y);
    if ed_h > 0 {
        screen.fill_rect(Rect::new(x, y, inner_w, ed_h), Style::default().bg(theme.bg));
        let (rows, cur_row) = editor_rows(c, inner_w.saturating_sub(2) as usize);
        let visible = ed_h as usize;
        let start = (cur_row + 1).saturating_sub(visible);
        for (i, display) in rows.iter().skip(start).take(visible).enumerate() {
            screen.put_str(
                x + 1,
                y + i as u16,
                inner_w.saturating_sub(2),
                display,
                Style::default().fg(theme.fg).bg(theme.bg),
            );
        }
    }

    screen.put_str(
        x,
        footer_y,
        inner_w,
        action_hint,
        Style::default().fg(theme.accent).bg(bg),
    );
}

#[allow(clippy::too_many_arguments)]
fn render_drawer(
    screen: &mut Screen,
    theme: &Theme,
    session: &LocalReviewSession,
    path: &str,
    side: PrDiffSide,
    line: usize,
    selected: usize,
    scroll: usize,
) {
    let rect = centered_rect(screen, 90, 26);
    let bg = theme.bg_alt;
    screen.fill_rect(rect, Style::default().bg(bg));
    let title = format!("Review Comments · {path}:L{line} ({})", side_label(side));
    screen.draw_box(
        rect,
        &title,
        Style::default().fg(theme.border_focused).bg(bg),
        Style::default().fg(theme.accent).bg(bg).bold(),
    );

    let x = rect.x + 2;
    let inner_w = rect.w.saturating_sub(4);
    let body_y = rect.y + 1;
    let footer_y = rect.y + rect.h - 2;
    let body_h = footer_y.saturating_sub(body_y) as usize;

    let items = session.review.items_at_line(path, side, line);
    let mut rendered: Vec<(String, Style)> = Vec::new();
    let active_idx = selected.min(items.len().saturating_sub(1));

    for (idx, c) in items.iter().enumerate() {
        let is_sel = idx == active_idx;
        let kind = if c.is_suggestion {
            "SUGGESTION"
        } else {
            "COMMENT"
        };
        rendered.push((
            format!(
                "{} ✎ {} #{} ({})",
                if is_sel { "▸" } else { " " },
                kind,
                c.id,
                c.line_range_label()
            ),
            Style::default()
                .fg(theme.accent)
                .bg(if is_sel { theme.bg_selected } else { bg })
                .bold(),
        ));
        for ctx in c.code_context.iter().take(4) {
            rendered.push((
                format!("    {:>4} │ {}", ctx.line, ctx.text),
                Style::default().fg(theme.fg_dim).bg(bg),
            ));
        }
        for wl in wrap_lines(&c.body, inner_w.saturating_sub(4) as usize) {
            rendered.push((format!("    {wl}"), Style::default().fg(theme.fg).bg(bg)));
        }
        rendered.push((String::new(), Style::default().bg(bg)));
    }

    if rendered.is_empty() {
        rendered.push((
            "No comments on this line. Press `c` to add one.".to_string(),
            Style::default().fg(theme.fg_muted).bg(bg),
        ));
    }

    let max_scroll = rendered.len().saturating_sub(body_h);
    let clamped = scroll.min(max_scroll);
    for (row, (text, style)) in rendered.iter().skip(clamped).take(body_h).enumerate() {
        screen.put_str(x, body_y + row as u16, inner_w, text, *style);
    }

    screen.put_str(
        x,
        footer_y,
        inner_w,
        "c:add  e:edit  d:drop  y:copy  Tab:next  j/k:scroll  Esc:close",
        Style::default().fg(theme.fg_muted).bg(bg),
    );
}

fn render_inbox(
    screen: &mut Screen,
    theme: &Theme,
    session: &LocalReviewSession,
    selected: usize,
    scroll: usize,
) {
    let rect = centered_rect(screen, 96, 26);
    let bg = theme.bg_alt;
    screen.fill_rect(rect, Style::default().bg(bg));
    screen.draw_box(
        rect,
        &format!(
            "Local Review Comments ({} · {})",
            session.review.comments.len(),
            session.review.scope_label
        ),
        Style::default().fg(theme.border_focused).bg(bg),
        Style::default().fg(theme.accent).bg(bg).bold(),
    );

    let x = rect.x + 2;
    let inner_w = rect.w.saturating_sub(4);
    let list_y = rect.y + 1;
    let footer_y = rect.y + rect.h - 2;
    let list_h = footer_y.saturating_sub(list_y) as usize;

    let comments = &session.review.comments;
    if comments.is_empty() {
        screen.put_str(
            x,
            list_y,
            inner_w,
            "No local review comments yet — press `gc` (or `V` + `c`/`gc`) in a diff to add one.",
            Style::default().fg(theme.fg_muted).bg(bg),
        );
    } else {
        let sel = selected.min(comments.len() - 1);
        let eff_scroll = if sel < scroll {
            sel
        } else if sel >= scroll + list_h {
            sel + 1 - list_h
        } else {
            scroll
        };

        for row in 0..list_h {
            let idx = eff_scroll + row;
            let Some(c) = comments.get(idx) else {
                break;
            };
            let ry = list_y + row as u16;
            let is_sel = idx == sel;
            let row_bg = if is_sel { theme.bg_selected } else { bg };
            screen.fill_rect(Rect::new(x, ry, inner_w, 1), Style::default().bg(row_bg));

            let kind = if c.is_suggestion { "suggest" } else { "comment" };
            let side_tag = if c.side == PrDiffSide::Left {
                " (OLD)"
            } else {
                ""
            };
            let txt = format!(
                "✎ [{kind}] {}:{}{} — {}",
                c.path,
                c.line_range_label(),
                side_tag,
                compact_snippet(&c.body, 52)
            );
            screen.put_str(
                x,
                ry,
                inner_w,
                &txt,
                Style::default().fg(theme.accent).bg(row_bg),
            );
        }
    }

    screen.put_str(
        x,
        footer_y,
        inner_w,
        "Enter:jump  e:edit  d:drop  y:copy all  R:export modal  Esc:close",
        Style::default().fg(theme.fg_muted).bg(bg),
    );
}

#[allow(clippy::too_many_arguments)]
fn render_export(
    screen: &mut Screen,
    theme: &Theme,
    session: &LocalReviewSession,
    focus: ExportFocus,
    selected: usize,
    scroll: usize,
    file_path: &str,
) {
    let rect = centered_rect(screen, 94, 28);
    let bg = theme.bg_alt;
    screen.fill_rect(rect, Style::default().bg(bg));
    screen.draw_box(
        rect,
        &format!(
            "Export Local Review ({} comment{})",
            session.review.comments.len(),
            if session.review.comments.len() == 1 { "" } else { "s" }
        ),
        Style::default().fg(theme.border_focused).bg(bg),
        Style::default().fg(theme.accent).bg(bg).bold(),
    );

    let x = rect.x + 2;
    let inner_w = rect.w.saturating_sub(4);
    let mut y = rect.y + 1;
    let footer_y = rect.y + rect.h - 2;

    // Format selector row
    let fmt_focused = focus == ExportFocus::Format;
    let fmt_hdr = if fmt_focused { "▾ Format: " } else { "  Format: " };
    screen.put_str(
        x,
        y,
        10,
        fmt_hdr,
        Style::default()
            .fg(if fmt_focused { theme.accent } else { theme.fg_muted })
            .bg(bg)
            .bold(),
    );
    let mut fx = x + 10;
    for (idx, fmt) in ReviewExportFormat::ALL.iter().enumerate() {
        let active = *fmt == session.export_format;
        let label = format!(" {}:{} ", idx + 1, fmt.label());
        let w = label.chars().count() as u16;
        let st = if active {
            Style::default().fg(theme.bg).bg(theme.accent).bold()
        } else {
            Style::default().fg(theme.fg_muted).bg(bg)
        };
        screen.put_str(fx, y, w, &label, st);
        fx += w + 2;
    }
    if fmt_focused {
        let tip = " (1-3 / h/l / ←/→)";
        let tw = tip.chars().count() as u16;
        if fx + tw <= x + inner_w {
            screen.put_str(fx, y, tw, tip, Style::default().fg(theme.fg_dim).bg(bg));
            fx += tw + 1;
        }
    }
    if session.stdout_on_exit {
        let badge = " [stdout on exit] ";
        let bw = badge.chars().count() as u16;
        if fx + bw <= x + inner_w {
            screen.put_str(
                fx,
                y,
                bw,
                badge,
                Style::default().fg(theme.ok).bg(bg).bold(),
            );
        }
    }
    y += 2;

    // Optional File Path row when writing to file
    if focus == ExportFocus::FilePath {
        screen.put_str(
            x,
            y,
            inner_w,
            "▾ Write export to file (Enter to save, Esc to cancel):",
            Style::default().fg(theme.warn).bg(bg).bold(),
        );
        y += 1;
        screen.fill_rect(Rect::new(x, y, inner_w, 1), Style::default().bg(theme.bg));
        screen.put_str(
            x + 1,
            y,
            inner_w.saturating_sub(2),
            &format!("{file_path}█"),
            Style::default().fg(theme.fg).bg(theme.bg),
        );
        y += 2;
    }

    // Overall summary box
    let sum_focused = focus == ExportFocus::Summary;
    screen.put_str(
        x,
        y,
        inner_w,
        if sum_focused {
            "▾ Overall Review Summary (typing — Esc/Tab to switch section, Ctrl-F: format):"
        } else {
            "  Overall Review Summary (Tab or i to edit):"
        },
        Style::default()
            .fg(if sum_focused { theme.accent } else { theme.fg_muted })
            .bg(bg)
            .bold(),
    );
    y += 1;

    let sum_h = 5u16.min(footer_y.saturating_sub(y + 4));
    if sum_h > 0 {
        screen.fill_rect(Rect::new(x, y, inner_w, sum_h), Style::default().bg(theme.bg));
        let sum_lines: Vec<&str> = if session.review.body.is_empty() {
            vec![""]
        } else {
            session.review.body.split('\n').collect()
        };
        let start = sum_lines.len().saturating_sub(sum_h as usize);
        for (i, l) in sum_lines.iter().skip(start).take(sum_h as usize).enumerate() {
            let is_last = start + i + 1 == sum_lines.len();
            let txt = if sum_focused && is_last {
                format!("{l}█")
            } else {
                (*l).to_string()
            };
            screen.put_str(
                x + 1,
                y + i as u16,
                inner_w.saturating_sub(2),
                &txt,
                Style::default().fg(theme.fg).bg(theme.bg),
            );
        }
        y += sum_h + 1;
    }

    // Comments list
    let list_focused = focus == ExportFocus::Comments;
    screen.put_str(
        x,
        y,
        inner_w,
        &format!(
            "{} Inline Comments ({}){}",
            if list_focused { "▾" } else { " " },
            session.review.comments.len(),
            if list_focused {
                "  [j/k:select  Enter:jump  e:edit  d:drop]"
            } else {
                ""
            }
        ),
        Style::default()
            .fg(if list_focused { theme.accent } else { theme.fg_muted })
            .bg(bg)
            .bold(),
    );
    y += 1;

    let list_h = footer_y.saturating_sub(y) as usize;
    if session.review.comments.is_empty() {
        if list_h > 0 {
            screen.put_str(
                x + 2,
                y,
                inner_w.saturating_sub(2),
                "(No inline comments — will export summary only)",
                Style::default().fg(theme.fg_dim).bg(bg),
            );
        }
    } else if list_h > 0 {
        let sel = selected.min(session.review.comments.len() - 1);
        let eff_scroll = if sel < scroll {
            sel
        } else if sel >= scroll + list_h {
            sel + 1 - list_h
        } else {
            scroll
        };
        for row in 0..list_h {
            let idx = eff_scroll + row;
            let Some(c) = session.review.comments.get(idx) else {
                break;
            };
            let ry = y + row as u16;
            let is_sel = list_focused && idx == sel;
            let row_bg = if is_sel { theme.bg_selected } else { bg };
            screen.fill_rect(Rect::new(x, ry, inner_w, 1), Style::default().bg(row_bg));

            let tag = if c.is_suggestion { "suggest" } else { "comment" };
            let row_txt = format!(
                "✎ [{tag}] {}:{} ({}) — {}",
                c.path,
                c.line_range_label(),
                side_label(c.side),
                compact_snippet(&c.body, 48)
            );
            screen.put_str(
                x,
                ry,
                inner_w,
                &row_txt,
                Style::default().fg(theme.fg).bg(row_bg),
            );
        }
    }

    let hint = if session.stdout_on_exit {
        "Ctrl-S:stdout & quit  y/Ctrl-Y:copy  w/Ctrl-W:file  1-3/Ctrl-F:format  Tab:section  Esc:close"
    } else {
        "y/Ctrl-Y:copy (keep)  Ctrl-S:copy & clear  w/Ctrl-W:file  1-3/Ctrl-F:format  Tab:section  Esc:close"
    };
    screen.put_str(
        x,
        footer_y,
        inner_w,
        hint,
        Style::default().fg(theme.accent).bg(bg),
    );
}

fn render_confirm_exit(
    screen: &mut Screen,
    theme: &Theme,
    session: &LocalReviewSession,
    quit_app: bool,
) {
    let rect = centered_rect(screen, 72, 10);
    let bg = theme.bg_alt;
    screen.fill_rect(rect, Style::default().bg(bg));
    screen.draw_box(
        rect,
        "Unexported Local Review Comments",
        Style::default().fg(theme.warn).bg(bg),
        Style::default().fg(theme.warn).bg(bg).bold(),
    );

    let x = rect.x + 2;
    let inner_w = rect.w.saturating_sub(4);
    let n = session.review.comments.len();
    let dest = if quit_app { "quitting" } else { "leaving" };
    let msg = if n > 0 {
        format!(
            "You have {n} unexported local review comment{}.",
            if n == 1 { "" } else { "s" }
        )
    } else {
        "You have an unexported review summary.".to_string()
    };
    screen.put_str(
        x,
        rect.y + 2,
        inner_w,
        &msg,
        Style::default().fg(theme.fg).bg(bg).bold(),
    );
    screen.put_str(
        x,
        rect.y + 4,
        inner_w,
        "[Y] Copy all to clipboard & quit   [R] Open Export Review modal",
        Style::default().fg(theme.accent).bg(bg),
    );
    screen.put_str(
        x,
        rect.y + 6,
        inner_w,
        &format!("[D] Discard drafts & continue {dest}   [Esc] Keep reviewing"),
        Style::default().fg(theme.fg_muted).bg(bg),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn composer(text: &str, cursor: Option<usize>) -> LocalComposerModal<()> {
        LocalComposerModal::new(
            String::new(),
            String::new(),
            (),
            Vec::new(),
            text.to_string(),
            cursor,
        )
    }

    #[test]
    fn editor_rows_finds_cursor_after_block_glyphs_in_text() {
        let (rows, cur_row) = editor_rows(&composer("██\nfoo\nbar", None), 20);
        assert_eq!(rows, ["██", "foo", "bar█"]);
        assert_eq!(cur_row, 2);
    }

    #[test]
    fn editor_rows_keeps_trailing_blank_line() {
        let (rows, cur_row) = editor_rows(&composer("foo\n", Some(3)), 20);
        assert_eq!(rows, ["foo█", ""]);
        assert_eq!(cur_row, 0);
    }
}
