//! PR Review Session state, inline thread metadata helpers, and interactive
//! review modals (comment/suggestion composer, thread drawer, PR thread inbox,
//! PR overview/timeline, CI checks & failed-log viewer, and atomic review submit).

use diffbandit_vcs::pr::{
    format_short_timestamp, PrCheckState, PrDetails, PrDiffScopeMode, PrDiffSide, PrReviewDecision,
    PrReviewThread, ReviewEvent, StagedComment, StagedReview,
};

use crate::pr_view::wrap_lines;
use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

/// What a [`ComposerModal`] will do when the user presses `Ctrl-S`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerTarget {
    /// Stage a new inline review comment or code suggestion.
    NewInline {
        path: String,
        side: PrDiffSide,
        start_line: Option<usize>,
        line: usize,
        is_suggestion: bool,
    },
    /// Stage a reply to an existing GitHub review thread.
    StageReply {
        thread_id: String,
        path: String,
        side: PrDiffSide,
        line: usize,
    },
    /// Edit an already-staged local comment/suggestion/reply.
    EditStaged { staged_id: u64 },
    /// Post a top-level PR conversation comment immediately via `gh pr comment`.
    PrTimelineComment,
}

#[derive(Debug, Clone)]
pub struct ComposerModal {
    pub title: String,
    pub subtitle: String,
    pub target: ComposerTarget,
    pub context_lines: Vec<String>,
    pub text: String,
}

impl ComposerModal {
    pub fn push_char(&mut self, c: char) {
        self.text.push(c);
    }

    pub fn push_newline(&mut self) {
        self.text.push('\n');
    }

    pub fn backspace(&mut self) {
        self.text.pop();
    }
}

/// Filter tabs inside the PR-wide Thread Inbox modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxFilter {
    Unresolved,
    Staged,
    All,
    Outdated,
}

impl InboxFilter {
    pub const ALL: [InboxFilter; 4] = [
        InboxFilter::Unresolved,
        InboxFilter::Staged,
        InboxFilter::All,
        InboxFilter::Outdated,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Unresolved => "Unresolved",
            Self::Staged => "Staged",
            Self::All => "All",
            Self::Outdated => "Outdated",
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }
}

/// One selectable entry in the PR-wide Thread Inbox.
#[derive(Debug, Clone)]
pub enum InboxEntry {
    Thread {
        thread_id: String,
        path: String,
        side: PrDiffSide,
        line: usize,
        is_resolved: bool,
        is_outdated: bool,
        author: String,
        snippet: String,
        comment_count: usize,
    },
    Staged {
        staged_id: u64,
        path: String,
        side: PrDiffSide,
        line: usize,
        is_suggestion: bool,
        is_reply: bool,
        snippet: String,
    },
}

impl InboxEntry {
    pub fn location(&self) -> (&str, PrDiffSide, usize) {
        match self {
            Self::Thread { path, side, line, .. } => (path.as_str(), *side, *line),
            Self::Staged { path, side, line, .. } => (path.as_str(), *side, *line),
        }
    }
}

/// Focus section inside the atomic Submit Review modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitFocus {
    Summary,
    Comments,
}

/// Active modal inside PR Review Mode.
#[derive(Debug, Clone)]
pub enum PrModal {
    Composer(ComposerModal),
    ThreadDrawer {
        path: String,
        side: PrDiffSide,
        line: usize,
        selected_item: usize,
        scroll: usize,
    },
    ThreadInbox {
        filter: InboxFilter,
        selected: usize,
        scroll: usize,
    },
    Overview {
        scroll: usize,
    },
    Checks {
        selected: usize,
        scroll: usize,
        /// When `Some`, viewing the fetched failed log for a workflow run.
        viewing_log: Option<(String, Vec<String>, usize)>,
    },
    SubmitReview {
        focus: SubmitFocus,
        selected_staged: usize,
        staged_scroll: usize,
    },
    ConfirmExit {
        quit_app: bool,
    },
}

/// Summary badge for rendering a line's review state without shifting row counts.
#[derive(Debug, Clone)]
pub struct LineThreadBadge {
    pub has_unresolved: bool,
    pub has_staged: bool,
    pub preview: String,
}

/// Live PR Review session attached to `App` while reviewing a Pull Request.
pub struct PrReviewSession {
    pub details: PrDetails,
    pub staged: StagedReview,
    pub scope_mode: PrDiffScopeMode,
    pub filter_unviewed_only: bool,
    pub filter_threads_only: bool,
    pub hide_resolved_threads: bool,
    pub visual_anchor: Option<(PrDiffSide, usize)>,
    pub objects_local: bool,
    pub modal: Option<PrModal>,
}

impl PrReviewSession {
    pub fn new(details: PrDetails, objects_local: bool) -> Self {
        let num = details.summary.number;
        let head = details.summary.head_oid.clone();
        Self {
            details,
            staged: StagedReview::new(num, head),
            scope_mode: PrDiffScopeMode::FullPr,
            filter_unviewed_only: false,
            filter_threads_only: false,
            hide_resolved_threads: false,
            visual_anchor: None,
            objects_local,
            modal: None,
        }
    }

    pub fn number(&self) -> u64 {
        self.details.summary.number
    }

    /// Return the visual line range `(side, start_line, end_line)` if visual
    /// range selection is active on `side`.
    pub fn visual_range(&self, side: PrDiffSide, cursor_line: usize) -> Option<(usize, usize)> {
        let (anchor_side, anchor_line) = self.visual_anchor?;
        if anchor_side != side {
            return None;
        }
        Some((anchor_line.min(cursor_line), anchor_line.max(cursor_line)))
    }

    /// Compute the inline gutter/pill badge for `(path, side, 1-based line)`.
    pub fn badge_for_line(
        &self,
        path: &str,
        side: PrDiffSide,
        line: usize,
    ) -> Option<LineThreadBadge> {
        let mut unresolved = 0usize;
        let mut resolved = 0usize;
        let mut first_thread: Option<&PrReviewThread> = None;

        for t in &self.details.threads {
            if t.path != path || t.side != side {
                continue;
            }
            if t.is_resolved && self.hide_resolved_threads {
                continue;
            }
            if t.display_line() == Some(line) {
                if t.is_resolved {
                    resolved += 1;
                } else {
                    unresolved += 1;
                    if first_thread.is_none() {
                        first_thread = Some(t);
                    }
                }
                if first_thread.is_none() {
                    first_thread = Some(t);
                }
            }
        }

        let mut staged_count = 0usize;
        let mut first_staged: Option<&StagedComment> = None;
        for c in &self.staged.comments {
            if c.path == path && c.side == side && c.line == line {
                staged_count += 1;
                if first_staged.is_none() {
                    first_staged = Some(c);
                }
            }
        }

        if unresolved == 0 && resolved == 0 && staged_count == 0 {
            return None;
        }

        let preview = if let Some(sc) = first_staged {
            let tag = if sc.reply_to_thread_id.is_some() {
                "reply"
            } else if sc.is_suggestion {
                "suggestion"
            } else {
                "staged"
            };
            format!("✎ {tag}: \"{}\"", compact_snippet(&sc.body, 36))
        } else if let Some(t) = first_thread {
            let author = t
                .first_comment()
                .map(|c| c.author.as_str())
                .unwrap_or("reviewer");
            let body = t
                .first_comment()
                .map(|c| compact_snippet(&c.body, 34))
                .unwrap_or_default();
            let count_s = if t.comments.len() > 1 {
                format!("{} ", t.comments.len())
            } else {
                String::new()
            };
            if t.is_resolved {
                format!("✓ {count_s}@{author}: \"{body}\"")
            } else {
                format!("◆ {count_s}@{author}: \"{body}\"")
            }
        } else {
            String::new()
        };

        Some(LineThreadBadge {
            has_unresolved: unresolved > 0,
            has_staged: staged_count > 0,
            preview,
        })
    }

    /// Return all 1-based line numbers on `(path, side)` that have a visible
    /// review thread or staged comment (used so unchanged-line folding keeps
    /// reviewed lines unfolded).
    pub fn commented_lines_for_file(&self, path: &str, side: PrDiffSide) -> Vec<usize> {
        let mut out = Vec::new();
        for t in &self.details.threads {
            if t.path != path || t.side != side {
                continue;
            }
            if t.is_resolved && self.hide_resolved_threads {
                continue;
            }
            if let Some(line) = t.display_line() {
                out.push(line);
            }
        }
        for c in &self.staged.comments {
            if c.path == path && c.side == side {
                out.push(c.line);
                if let Some(s) = c.start_line {
                    out.push(s);
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Return all threads and staged comments anchored at `(path, side, line)`.
    pub fn items_at_line(
        &self,
        path: &str,
        side: PrDiffSide,
        line: usize,
    ) -> (Vec<&PrReviewThread>, Vec<&StagedComment>) {
        let threads: Vec<&PrReviewThread> = self
            .details
            .threads
            .iter()
            .filter(|t| t.path == path && t.side == side && t.display_line() == Some(line))
            .collect();
        let staged: Vec<&StagedComment> = self
            .staged
            .comments
            .iter()
            .filter(|c| c.path == path && c.side == side && c.line == line)
            .collect();
        (threads, staged)
    }

    /// Build the filtered list of entries for the PR-wide Thread Inbox.
    pub fn inbox_entries(&self, filter: InboxFilter) -> Vec<InboxEntry> {
        let mut items = Vec::new();
        if matches!(filter, InboxFilter::Staged | InboxFilter::All) {
            for c in &self.staged.comments {
                items.push(InboxEntry::Staged {
                    staged_id: c.id,
                    path: c.path.clone(),
                    side: c.side,
                    line: c.line,
                    is_suggestion: c.is_suggestion,
                    is_reply: c.reply_to_thread_id.is_some(),
                    snippet: compact_snippet(&c.body, 64),
                });
            }
        }
        if filter != InboxFilter::Staged {
            for t in &self.details.threads {
                let keep = match filter {
                    InboxFilter::Unresolved => !t.is_resolved,
                    InboxFilter::Outdated => t.is_outdated,
                    InboxFilter::All => true,
                    InboxFilter::Staged => false,
                };
                if !keep {
                    continue;
                }
                let author = t
                    .first_comment()
                    .map(|c| c.author.clone())
                    .unwrap_or_else(|| "reviewer".to_string());
                let snippet = t
                    .first_comment()
                    .map(|c| compact_snippet(&c.body, 64))
                    .unwrap_or_default();
                items.push(InboxEntry::Thread {
                    thread_id: t.id.clone(),
                    path: t.path.clone(),
                    side: t.side,
                    line: t.display_line().unwrap_or(1),
                    is_resolved: t.is_resolved,
                    is_outdated: t.is_outdated,
                    author,
                    snippet,
                    comment_count: t.comments.len(),
                });
            }
        }
        items
    }

    /// Collect sorted jump targets `(path, side, line)` for `]t` / `[t` navigation
    /// across unresolved threads and staged comments.
    pub fn thread_jump_targets(&self, include_resolved: bool) -> Vec<(String, PrDiffSide, usize)> {
        let mut out: Vec<(String, PrDiffSide, usize)> = Vec::new();
        for t in &self.details.threads {
            if !include_resolved && t.is_resolved {
                continue;
            }
            let line = t.display_line().unwrap_or(1);
            let key = (t.path.clone(), t.side, line);
            if !out.contains(&key) {
                out.push(key);
            }
        }
        for c in &self.staged.comments {
            let key = (c.path.clone(), c.side, c.line);
            if !out.contains(&key) {
                out.push(key);
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
        out
    }

    /// Render the currently active PR modal (if any) centered over the screen.
    pub fn render_modal(&self, screen: &mut Screen, theme: &Theme) {
        let Some(ref modal) = self.modal else {
            return;
        };
        match modal {
            PrModal::Composer(c) => render_composer_modal(screen, theme, c),
            PrModal::ThreadDrawer {
                path,
                side,
                line,
                selected_item,
                scroll,
            } => render_thread_drawer(screen, theme, self, path, *side, *line, *selected_item, *scroll),
            PrModal::ThreadInbox {
                filter,
                selected,
                scroll,
            } => render_thread_inbox(screen, theme, self, *filter, *selected, *scroll),
            PrModal::Overview { scroll } => render_overview_modal(screen, theme, self, *scroll),
            PrModal::Checks {
                selected,
                scroll,
                viewing_log,
            } => render_checks_modal(screen, theme, self, *selected, *scroll, viewing_log.as_ref()),
            PrModal::SubmitReview {
                focus,
                selected_staged,
                staged_scroll,
            } => render_submit_modal(
                screen,
                theme,
                self,
                *focus,
                *selected_staged,
                *staged_scroll,
            ),
            PrModal::ConfirmExit { quit_app } => {
                render_confirm_exit_modal(screen, theme, self, *quit_app)
            }
        }
    }
}

pub fn compact_snippet(body: &str, max_chars: usize) -> String {
    let first_meaningful = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("```"))
        .unwrap_or(body.trim());
    let mut s: String = first_meaningful.chars().take(max_chars).collect();
    if first_meaningful.chars().count() > max_chars {
        s.push('…');
    }
    s
}

fn centered_rect(screen: &Screen, max_w: u16, max_h: u16) -> Rect {
    let w = max_w.min(screen.width.saturating_sub(4)).max(24);
    let h = max_h.min(screen.height.saturating_sub(4)).max(8);
    let x = (screen.width.saturating_sub(w)) / 2;
    let y = (screen.height.saturating_sub(h)) / 2;
    Rect::new(x, y, w, h)
}

fn render_composer_modal(screen: &mut Screen, theme: &Theme, c: &ComposerModal) {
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

    // Context code snippet preview (up to 4 lines)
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

    // Multiline editor box
    let ed_h = footer_y.saturating_sub(y);
    if ed_h > 0 {
        screen.fill_rect(Rect::new(x, y, inner_w, ed_h), Style::default().bg(theme.bg));
        let raw_lines: Vec<&str> = if c.text.is_empty() {
            vec![""]
        } else {
            c.text.split('\n').collect()
        };
        let visible = ed_h as usize;
        let start = raw_lines.len().saturating_sub(visible);
        for (i, line) in raw_lines.iter().skip(start).take(visible).enumerate() {
            let is_last = start + i + 1 == raw_lines.len();
            let display = if is_last {
                format!("{line}█")
            } else {
                (*line).to_string()
            };
            screen.put_str(
                x + 1,
                y + i as u16,
                inner_w.saturating_sub(2),
                &display,
                Style::default().fg(theme.fg).bg(theme.bg),
            );
        }
    }

    let action_hint = match c.target {
        ComposerTarget::PrTimelineComment => "Ctrl-S: post PR comment   Enter: newline   Esc: cancel",
        ComposerTarget::EditStaged { .. } => "Ctrl-S: save edit   Enter: newline   Esc: cancel",
        _ => "Ctrl-S: stage for review   Enter: newline   Esc: cancel",
    };
    screen.put_str(
        x,
        footer_y,
        inner_w,
        action_hint,
        Style::default().fg(theme.accent).bg(bg),
    );
}

#[allow(clippy::too_many_arguments)]
fn render_thread_drawer(
    screen: &mut Screen,
    theme: &Theme,
    session: &PrReviewSession,
    path: &str,
    side: PrDiffSide,
    line: usize,
    selected_item: usize,
    scroll: usize,
) {
    let rect = centered_rect(screen, 92, 28);
    let bg = theme.bg_alt;
    screen.fill_rect(rect, Style::default().bg(bg));
    let title = format!("Review Thread · {path}:L{line} ({})", side.short_label());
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

    let (threads, staged) = session.items_at_line(path, side, line);
    let mut rendered: Vec<(String, Style)> = Vec::new();
    let total_items = threads.len() + staged.len();
    let active_idx = selected_item.min(total_items.saturating_sub(1));

    for (idx, t) in threads.iter().enumerate() {
        let is_sel = idx == active_idx;
        let state_tag = match (t.is_resolved, t.is_outdated) {
            (true, true) => "[RESOLVED · OUTDATED]",
            (true, false) => "[RESOLVED]",
            (false, true) => "[OUTDATED]",
            (false, false) => "[UNRESOLVED]",
        };
        let hdr = format!(
            "{} Thread #{} {} · {} comment{}",
            if is_sel { "▸" } else { " " },
            idx + 1,
            state_tag,
            t.comments.len(),
            if t.comments.len() == 1 { "" } else { "s" }
        );
        let hdr_fg = if t.is_resolved { theme.ok } else { theme.warn };
        rendered.push((
            hdr,
            Style::default()
                .fg(hdr_fg)
                .bg(if is_sel { theme.bg_selected } else { bg })
                .bold(),
        ));

        for cm in &t.comments {
            let role = if cm.author_association.is_empty() || cm.author_association == "NONE" {
                String::new()
            } else {
                format!(" [{}]", cm.author_association)
            };
            rendered.push((
                format!(
                    "  @{}{} · {}",
                    cm.author,
                    role,
                    format_short_timestamp(&cm.created_at)
                ),
                Style::default().fg(theme.accent).bg(bg),
            ));
            for wl in wrap_lines(&cm.body, inner_w.saturating_sub(4) as usize) {
                let st = if wl.starts_with("```") {
                    Style::default().fg(theme.fg_dim).bg(bg)
                } else {
                    Style::default().fg(theme.fg).bg(bg)
                };
                rendered.push((format!("    {wl}"), st));
            }
            rendered.push((String::new(), Style::default().bg(bg)));
        }

        // Show locally staged replies targeted at this thread
        for sc in session
            .staged
            .comments
            .iter()
            .filter(|c| c.reply_to_thread_id.as_deref() == Some(t.id.as_str()))
        {
            rendered.push((
                format!("  ✎ STAGED REPLY (#{} · unsent)", sc.id),
                Style::default().fg(theme.warn).bg(bg).bold(),
            ));
            for wl in wrap_lines(&sc.body, inner_w.saturating_sub(4) as usize) {
                rendered.push((format!("    {wl}"), Style::default().fg(theme.fg).bg(bg)));
            }
            rendered.push((String::new(), Style::default().bg(bg)));
        }
    }

    for (s_off, sc) in staged.iter().enumerate() {
        let idx = threads.len() + s_off;
        let is_sel = idx == active_idx;
        let kind = if sc.reply_to_thread_id.is_some() {
            "STAGED REPLY"
        } else if sc.is_suggestion {
            "STAGED SUGGESTION"
        } else {
            "STAGED COMMENT"
        };
        rendered.push((
            format!(
                "{} ✎ {} ({}, unsent)",
                if is_sel { "▸" } else { " " },
                kind,
                sc.line_range_label()
            ),
            Style::default()
                .fg(theme.accent)
                .bg(if is_sel { theme.bg_selected } else { bg })
                .bold(),
        ));
        for wl in wrap_lines(&sc.body, inner_w.saturating_sub(4) as usize) {
            rendered.push((format!("    {wl}"), Style::default().fg(theme.fg).bg(bg)));
        }
        rendered.push((String::new(), Style::default().bg(bg)));
    }

    if rendered.is_empty() {
        rendered.push((
            "No threads or staged comments on this line. Press `c` to add one.".to_string(),
            Style::default().fg(theme.fg_muted).bg(bg),
        ));
    }

    let max_scroll = rendered.len().saturating_sub(body_h);
    let clamped_scroll = scroll.min(max_scroll);
    for (row, (text, style)) in rendered
        .iter()
        .skip(clamped_scroll)
        .take(body_h)
        .enumerate()
    {
        screen.put_str(x, body_y + row as u16, inner_w, text, *style);
    }

    let hint = "r:stage reply  x:resolve/unresolve  e:edit staged  d:drop staged  Tab:next  j/k:scroll  Esc:close";
    screen.put_str(
        x,
        footer_y,
        inner_w,
        hint,
        Style::default().fg(theme.fg_muted).bg(bg),
    );
}

fn render_thread_inbox(
    screen: &mut Screen,
    theme: &Theme,
    session: &PrReviewSession,
    filter: InboxFilter,
    selected: usize,
    scroll: usize,
) {
    let rect = centered_rect(screen, 98, 28);
    let bg = theme.bg_alt;
    screen.fill_rect(rect, Style::default().bg(bg));
    screen.draw_box(
        rect,
        &format!("PR #{} Thread Inbox", session.number()),
        Style::default().fg(theme.border_focused).bg(bg),
        Style::default().fg(theme.accent).bg(bg).bold(),
    );

    let x = rect.x + 2;
    let inner_w = rect.w.saturating_sub(4);
    let tab_y = rect.y + 1;
    let list_y = rect.y + 3;
    let footer_y = rect.y + rect.h - 2;
    let list_h = footer_y.saturating_sub(list_y) as usize;

    // Filter tabs
    let mut tx = x;
    for f in InboxFilter::ALL {
        let active = f == filter;
        let count = session.inbox_entries(f).len();
        let pill = if active {
            format!(" [{} ({count})] ", f.label())
        } else {
            format!("  {} ({count})  ", f.label())
        };
        let pw = pill.chars().count() as u16;
        let st = if active {
            Style::default().fg(theme.bg).bg(theme.accent).bold()
        } else {
            Style::default().fg(theme.fg_muted).bg(bg)
        };
        if tx + pw <= x + inner_w {
            screen.put_str(tx, tab_y, pw, &pill, st);
        }
        tx += pw + 1;
    }

    let entries = session.inbox_entries(filter);
    if entries.is_empty() {
        screen.put_str(
            x,
            list_y,
            inner_w,
            &format!("No items in '{}' (press Tab to switch filter)", filter.label()),
            Style::default().fg(theme.fg_muted).bg(bg),
        );
    } else {
        let sel = selected.min(entries.len() - 1);
        let eff_scroll = if sel < scroll {
            sel
        } else if sel >= scroll + list_h {
            sel + 1 - list_h
        } else {
            scroll
        };

        for row in 0..list_h {
            let idx = eff_scroll + row;
            let Some(item) = entries.get(idx) else {
                break;
            };
            let ry = list_y + row as u16;
            let is_sel = idx == sel;
            let row_bg = if is_sel { theme.bg_selected } else { bg };
            screen.fill_rect(Rect::new(x, ry, inner_w, 1), Style::default().bg(row_bg));

            match item {
                InboxEntry::Thread {
                    path,
                    line,
                    is_resolved,
                    is_outdated,
                    author,
                    snippet,
                    comment_count,
                    ..
                } => {
                    let icon = if *is_resolved { "✓" } else { "◆" };
                    let fg = if *is_resolved { theme.ok } else { theme.warn };
                    let out_tag = if *is_outdated { " [outdated]" } else { "" };
                    let line_txt = format!(
                        "{icon} {path}:L{line}{out_tag} ({comment_count}) @{author}: {snippet}"
                    );
                    screen.put_str(x, ry, inner_w, &line_txt, Style::default().fg(fg).bg(row_bg));
                }
                InboxEntry::Staged {
                    path,
                    line,
                    is_suggestion,
                    is_reply,
                    snippet,
                    ..
                } => {
                    let kind = if *is_reply {
                        "staged reply"
                    } else if *is_suggestion {
                        "staged suggestion"
                    } else {
                        "staged"
                    };
                    let line_txt = format!("✎ [{kind}] {path}:L{line} — {snippet}");
                    screen.put_str(
                        x,
                        ry,
                        inner_w,
                        &line_txt,
                        Style::default().fg(theme.accent).bg(row_bg),
                    );
                }
            }
        }
    }

    screen.put_str(
        x,
        footer_y,
        inner_w,
        "Enter:jump to file & line   Tab/f:switch filter   x:resolve/unresolve   d:drop staged   Esc:close",
        Style::default().fg(theme.fg_muted).bg(bg),
    );
}

fn render_overview_modal(screen: &mut Screen, theme: &Theme, session: &PrReviewSession, scroll: usize) {
    let rect = centered_rect(screen, 96, 30);
    let bg = theme.bg_alt;
    screen.fill_rect(rect, Style::default().bg(bg));
    let s = &session.details.summary;
    screen.draw_box(
        rect,
        &format!("PR #{} Overview & Conversation", s.number),
        Style::default().fg(theme.border_focused).bg(bg),
        Style::default().fg(theme.accent).bg(bg).bold(),
    );

    let x = rect.x + 2;
    let inner_w = rect.w.saturating_sub(4);
    let body_y = rect.y + 1;
    let footer_y = rect.y + rect.h - 2;
    let body_h = footer_y.saturating_sub(body_y) as usize;

    let mut lines: Vec<(String, Style)> = Vec::new();
    lines.push((
        format!("#{} {}", s.number, s.title),
        Style::default().fg(theme.fg).bg(bg).bold(),
    ));
    lines.push((
        format!(
            "{} → {}   by @{}   {} · {}",
            s.head_ref,
            s.base_ref,
            s.author,
            if s.is_draft { "DRAFT" } else { s.state.as_str() },
            s.review_decision.label()
        ),
        Style::default().fg(theme.accent).bg(bg),
    ));
    if !s.labels.is_empty() {
        lines.push((
            format!("Labels: {}", s.labels.join(", ")),
            Style::default().fg(theme.fg_muted).bg(bg),
        ));
    }
    lines.push((
        "─".repeat(inner_w as usize),
        Style::default().fg(theme.border).bg(bg),
    ));

    // Description
    lines.push(("Description".to_string(), Style::default().fg(theme.accent).bg(bg).bold()));
    if s.body.trim().is_empty() {
        lines.push((
            "  (No description)".to_string(),
            Style::default().fg(theme.fg_dim).bg(bg),
        ));
    } else {
        for wl in wrap_lines(&s.body, inner_w.saturating_sub(2) as usize) {
            lines.push((format!("  {wl}"), Style::default().fg(theme.fg).bg(bg)));
        }
    }
    lines.push((String::new(), Style::default().bg(bg)));

    // Reviews
    if !session.details.reviews.is_empty() {
        lines.push((
            format!("Reviews ({})", session.details.reviews.len()),
            Style::default().fg(theme.accent).bg(bg).bold(),
        ));
        for rev in &session.details.reviews {
            let fg = match rev.state.as_str() {
                "APPROVED" => theme.ok,
                "CHANGES_REQUESTED" => theme.error,
                _ => theme.fg_muted,
            };
            lines.push((
                format!(
                    "  @{} · {} · {}",
                    rev.author,
                    rev.state,
                    format_short_timestamp(&rev.submitted_at)
                ),
                Style::default().fg(fg).bg(bg),
            ));
            if !rev.body.trim().is_empty() {
                for wl in wrap_lines(&rev.body, inner_w.saturating_sub(4) as usize) {
                    lines.push((format!("    {wl}"), Style::default().fg(theme.fg).bg(bg)));
                }
            }
        }
        lines.push((String::new(), Style::default().bg(bg)));
    }

    // Timeline Conversation Comments
    lines.push((
        format!("Conversation ({})", session.details.timeline_comments.len()),
        Style::default().fg(theme.accent).bg(bg).bold(),
    ));
    if session.details.timeline_comments.is_empty() {
        lines.push((
            "  (No conversation comments yet — press `c` to post one)".to_string(),
            Style::default().fg(theme.fg_dim).bg(bg),
        ));
    } else {
        for cm in &session.details.timeline_comments {
            lines.push((
                format!(
                    "  @{} · {}",
                    cm.author,
                    format_short_timestamp(&cm.created_at)
                ),
                Style::default().fg(theme.accent).bg(bg),
            ));
            for wl in wrap_lines(&cm.body, inner_w.saturating_sub(4) as usize) {
                lines.push((format!("    {wl}"), Style::default().fg(theme.fg).bg(bg)));
            }
            lines.push((String::new(), Style::default().bg(bg)));
        }
    }

    let max_scroll = lines.len().saturating_sub(body_h);
    let clamped = scroll.min(max_scroll);
    for (row, (txt, st)) in lines.iter().skip(clamped).take(body_h).enumerate() {
        screen.put_str(x, body_y + row as u16, inner_w, txt, *st);
    }

    screen.put_str(
        x,
        footer_y,
        inner_w,
        "j/k/Ctrl-d/Ctrl-u:scroll   c:add PR comment   x:open in browser   Esc:close",
        Style::default().fg(theme.fg_muted).bg(bg),
    );
}

fn render_checks_modal(
    screen: &mut Screen,
    theme: &Theme,
    session: &PrReviewSession,
    selected: usize,
    scroll: usize,
    viewing_log: Option<&(String, Vec<String>, usize)>,
) {
    let rect = centered_rect(screen, 102, 30);
    let bg = theme.bg_alt;
    screen.fill_rect(rect, Style::default().bg(bg));

    let x = rect.x + 2;
    let inner_w = rect.w.saturating_sub(4);
    let body_y = rect.y + 1;
    let footer_y = rect.y + rect.h - 2;
    let body_h = footer_y.saturating_sub(body_y) as usize;

    if let Some((check_name, log_lines, log_scroll)) = viewing_log {
        screen.draw_box(
            rect,
            &format!("CI Failed Log · {check_name}"),
            Style::default().fg(theme.border_focused).bg(bg),
            Style::default().fg(theme.error).bg(bg).bold(),
        );
        let max_sc = log_lines.len().saturating_sub(body_h);
        let clamped = (*log_scroll).min(max_sc);
        for (row, line) in log_lines.iter().skip(clamped).take(body_h).enumerate() {
            let fg = if line.contains("error") || line.contains("FAIL") || line.contains("Error") {
                theme.error
            } else if line.contains("warn") || line.contains("WARN") {
                theme.warn
            } else {
                theme.fg
            };
            screen.put_str(x, body_y + row as u16, inner_w, line, Style::default().fg(fg).bg(bg));
        }
        screen.put_str(
            x,
            footer_y,
            inner_w,
            "j/k/Ctrl-d/Ctrl-u/g/G:scroll log   Esc:back to checks list",
            Style::default().fg(theme.fg_muted).bg(bg),
        );
        return;
    }

    let s = &session.details.summary;
    screen.draw_box(
        rect,
        &format!(
            "CI Checks · PR #{} ({} passed / {} failed / {} pending)",
            s.number, s.checks_passed, s.checks_failed, s.checks_pending
        ),
        Style::default().fg(theme.border_focused).bg(bg),
        Style::default().fg(theme.accent).bg(bg).bold(),
    );

    let checks = &session.details.checks;
    if checks.is_empty() {
        screen.put_str(
            x,
            body_y,
            inner_w,
            "No CI checks reported on the head commit.",
            Style::default().fg(theme.fg_muted).bg(bg),
        );
    } else {
        let sel = selected.min(checks.len() - 1);
        let eff_scroll = if sel < scroll {
            sel
        } else if sel >= scroll + body_h {
            sel + 1 - body_h
        } else {
            scroll
        };

        for row in 0..body_h {
            let idx = eff_scroll + row;
            let Some(ch) = checks.get(idx) else {
                break;
            };
            let ry = body_y + row as u16;
            let is_sel = idx == sel;
            let row_bg = if is_sel { theme.bg_selected } else { bg };
            screen.fill_rect(Rect::new(x, ry, inner_w, 1), Style::default().bg(row_bg));

            let fg = match ch.state {
                PrCheckState::Success => theme.ok,
                PrCheckState::Failure => theme.error,
                PrCheckState::Pending => theme.warn,
                PrCheckState::Neutral => theme.fg_dim,
            };
            let wf = if ch.workflow.is_empty() {
                String::new()
            } else {
                format!(" [{}]", ch.workflow)
            };
            let status = if !ch.conclusion.is_empty() {
                ch.conclusion.as_str()
            } else {
                ch.status.as_str()
            };
            let run_tag = if ch.run_id.is_some() {
                "  [Enter: view log]"
            } else {
                ""
            };
            let line_txt = format!("{} {}{} — {}{}", ch.state.icon(), ch.name, wf, status, run_tag);
            screen.put_str(x, ry, inner_w, &line_txt, Style::default().fg(fg).bg(row_bg));
        }
    }

    screen.put_str(
        x,
        footer_y,
        inner_w,
        "j/k:select   Enter:inspect failed Actions log (gh run view)   Esc:close",
        Style::default().fg(theme.fg_muted).bg(bg),
    );
}

fn render_submit_modal(
    screen: &mut Screen,
    theme: &Theme,
    session: &PrReviewSession,
    focus: SubmitFocus,
    selected_staged: usize,
    staged_scroll: usize,
) {
    let rect = centered_rect(screen, 92, 28);
    let bg = theme.bg_alt;
    screen.fill_rect(rect, Style::default().bg(bg));
    screen.draw_box(
        rect,
        &format!(
            "Submit Review · PR #{} ({} staged)",
            session.number(),
            session.staged.comments.len()
        ),
        Style::default().fg(theme.border_focused).bg(bg),
        Style::default().fg(theme.accent).bg(bg).bold(),
    );

    let x = rect.x + 2;
    let inner_w = rect.w.saturating_sub(4);
    let mut y = rect.y + 1;
    let footer_y = rect.y + rect.h - 2;

    // Event selector row
    screen.put_str(
        x,
        y,
        10,
        "Verdict: ",
        Style::default().fg(theme.fg_muted).bg(bg),
    );
    let mut ex = x + 9;
    for (idx, ev) in ReviewEvent::ALL.iter().enumerate() {
        let active = *ev == session.staged.event;
        let label = format!(" {}:{} ", idx + 1, ev.label());
        let w = label.chars().count() as u16;
        let st = if active {
            let pill_bg = match ev {
                ReviewEvent::Approve => theme.ok,
                ReviewEvent::RequestChanges => theme.error,
                ReviewEvent::Comment => theme.accent,
            };
            Style::default().fg(theme.bg).bg(pill_bg).bold()
        } else {
            Style::default().fg(theme.fg_muted).bg(bg)
        };
        screen.put_str(ex, y, w, &label, st);
        ex += w + 2;
    }
    y += 2;

    // Overall summary box
    let sum_focused = focus == SubmitFocus::Summary;
    screen.put_str(
        x,
        y,
        inner_w,
        if sum_focused {
            "▾ Overall Review Summary (typing here — Tab to inspect staged comments):"
        } else {
            "  Overall Review Summary (Tab to edit):"
        },
        Style::default()
            .fg(if sum_focused { theme.accent } else { theme.fg_muted })
            .bg(bg)
            .bold(),
    );
    y += 1;

    let sum_h = 6u16.min(footer_y.saturating_sub(y + 4));
    screen.fill_rect(Rect::new(x, y, inner_w, sum_h), Style::default().bg(theme.bg));
    let sum_lines: Vec<&str> = if session.staged.body.is_empty() {
        vec![""]
    } else {
        session.staged.body.split('\n').collect()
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

    // Staged comments list
    let list_focused = focus == SubmitFocus::Comments;
    screen.put_str(
        x,
        y,
        inner_w,
        &format!(
            "{} Staged Inline Comments & Replies ({}){}",
            if list_focused { "▾" } else { " " },
            session.staged.comments.len(),
            if list_focused {
                "  [j/k:select  Enter:jump  d:drop]"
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
    if session.staged.comments.is_empty() {
        if list_h > 0 {
            screen.put_str(
                x + 2,
                y,
                inner_w.saturating_sub(2),
                "(No staged inline comments — will submit overall verdict/summary only)",
                Style::default().fg(theme.fg_dim).bg(bg),
            );
        }
    } else if list_h > 0 {
        let sel = selected_staged.min(session.staged.comments.len() - 1);
        let eff_scroll = if sel < staged_scroll {
            sel
        } else if sel >= staged_scroll + list_h {
            sel + 1 - list_h
        } else {
            staged_scroll
        };
        for row in 0..list_h {
            let idx = eff_scroll + row;
            let Some(c) = session.staged.comments.get(idx) else {
                break;
            };
            let ry = y + row as u16;
            let is_sel = list_focused && idx == sel;
            let row_bg = if is_sel { theme.bg_selected } else { bg };
            screen.fill_rect(Rect::new(x, ry, inner_w, 1), Style::default().bg(row_bg));

            let tag = if c.reply_to_thread_id.is_some() {
                "reply"
            } else if c.is_suggestion {
                "suggestion"
            } else {
                "comment"
            };
            let row_txt = format!(
                "✎ [{tag}] {}:{} ({}) — {}",
                c.path,
                c.line_range_label(),
                c.side.short_label(),
                compact_snippet(&c.body, 48)
            );
            screen.put_str(x, ry, inner_w, &row_txt, Style::default().fg(theme.fg).bg(row_bg));
        }
    }

    screen.put_str(
        x,
        footer_y,
        inner_w,
        "Ctrl-S:submit review  Ctrl-Y:copy  Ctrl-1/2/3 (or Alt-v):verdict  Tab:focus  Esc:cancel",
        Style::default().fg(theme.accent).bg(bg),
    );
}

fn render_confirm_exit_modal(
    screen: &mut Screen,
    theme: &Theme,
    session: &PrReviewSession,
    quit_app: bool,
) {
    let rect = centered_rect(screen, 66, 9);
    let bg = theme.bg_alt;
    screen.fill_rect(rect, Style::default().bg(bg));
    screen.draw_box(
        rect,
        "Unsent Staged Review Comments",
        Style::default().fg(theme.warn).bg(bg),
        Style::default().fg(theme.warn).bg(bg).bold(),
    );

    let x = rect.x + 2;
    let inner_w = rect.w.saturating_sub(4);
    let n = session.staged.comments.len();
    let dest = if quit_app { "quitting" } else { "leaving PR review" };
    screen.put_str(
        x,
        rect.y + 2,
        inner_w,
        &format!(
            "PR #{} has {n} staged comment{} not yet submitted.",
            session.number(),
            if n == 1 { "" } else { "s" }
        ),
        Style::default().fg(theme.fg).bg(bg).bold(),
    );
    screen.put_str(
        x,
        rect.y + 4,
        inner_w,
        &format!("[S] Open Submit Review modal   [D] Discard drafts & continue {dest}"),
        Style::default().fg(theme.accent).bg(bg),
    );
    screen.put_str(
        x,
        rect.y + 6,
        inner_w,
        "[Esc] Keep reviewing",
        Style::default().fg(theme.fg_muted).bg(bg),
    );
}

/// Strip repetitive `job\tstep\t2026-12-10T...Z ` prefixes from `gh run view --log-failed`
/// lines so actual compiler/test failures fit comfortably inside the modal.
pub fn clean_gh_actions_log_line(raw: &str) -> String {
    let mut rest = raw;
    // `gh run view --log-failed` separates `job\tstep\t<iso-timestamp> <message>` with tabs.
    let mut tab_parts = raw.splitn(3, '\t');
    if let (Some(_job), Some(_step), Some(after)) =
        (tab_parts.next(), tab_parts.next(), tab_parts.next())
    {
        rest = after;
    }
    // Strip leading ISO timestamp `YYYY-MM-DDTHH:MM:SS...Z ` if present.
    if rest.len() > 22
        && rest.as_bytes().get(4) == Some(&b'-')
        && rest.as_bytes().get(10) == Some(&b'T')
    {
        if let Some(sp) = rest.find(' ') {
            if rest[..sp].ends_with('Z') {
                rest = &rest[sp + 1..];
            }
        }
    }
    rest.to_string()
}

/// Choose an initial scroll line that lands directly on the first error/failure
/// (with a few lines of leading context), or near the bottom of the log.
pub fn find_ci_failure_scroll(lines: &[String]) -> usize {
    if let Some(idx) = lines.iter().position(|l| {
        l.contains("##[error]")
            || l.contains("FAILED")
            || l.contains("error[E")
            || l.contains("Error:")
            || l.contains("FAIL ")
    }) {
        idx.saturating_sub(3)
    } else {
        lines.len().saturating_sub(24)
    }
}

/// Helper to format a status pill for the active PR Review header.
pub fn pr_header_summary(session: &PrReviewSession) -> String {
    let d = &session.details;
    let s = &d.summary;
    let viewed = d.viewed_file_count();
    let total = d.files.len();
    let unres = d.unresolved_thread_count();
    let staged = session.staged.comments.len();
    let scope = session.scope_mode.label(&d.commits);
    let ci = if s.checks_total > 0 {
        format!("CI {} {}/{}", s.check_state.icon(), s.checks_passed, s.checks_total)
    } else {
        "CI —".to_string()
    };
    let decision = match s.review_decision {
        PrReviewDecision::Approved => " · ✓ Approved",
        PrReviewDecision::ChangesRequested => " · ✗ Changes",
        _ => "",
    };
    format!(
        "PR #{} [{}] · Viewed {}/{} · ◆ {} · ✎ {} staged · {}{}",
        s.number, scope, viewed, total, unres, staged, ci, decision
    )
}
