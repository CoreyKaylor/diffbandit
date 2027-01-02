//! Full-width Pull Request Browser Workspace (`6` / `diffbandit pr`) powered
//! by the `gh` CLI, with preset filter tabs, fuzzy search, CI/review badges,
//! and a live right-hand preview pane (description, checks, commits, files).

use std::collections::HashMap;
use std::path::Path;

use diffbandit_vcs::pr::{
    self, format_short_timestamp, PrCheckState, PrDetails, PrFilter, PrReviewDecision, PrSummary,
};
use diffbandit_vcs::FileStatus;

use crate::fuzzy::fuzzy_matches_fields;
use crate::screen::{Rect, Screen, Style};
use crate::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrBrowserFocus {
    List,
    Files,
}

#[derive(Debug, Clone, Default)]
pub struct PrBrowserLayout {
    pub list_body: Rect,
    pub files_rect: Rect,
}

pub struct PrView {
    pub filter_tab: PrFilter,
    pub prs: Vec<PrSummary>,
    pub visible_indices: Vec<usize>,
    pub search_filter: String,
    pub selected: usize,
    pub scroll: usize,
    pub focus: PrBrowserFocus,
    pub selected_file: usize,
    pub files_scroll: usize,
    pub details_cache: HashMap<u64, PrDetails>,
    pub last_error: Option<String>,
    pub loaded_once: bool,
    pub layout: PrBrowserLayout,
}

impl Default for PrView {
    fn default() -> Self {
        Self::new()
    }
}

impl PrView {
    pub fn new() -> Self {
        Self {
            filter_tab: PrFilter::Open,
            prs: Vec::new(),
            visible_indices: Vec::new(),
            search_filter: String::new(),
            selected: 0,
            scroll: 0,
            focus: PrBrowserFocus::List,
            selected_file: 0,
            files_scroll: 0,
            details_cache: HashMap::new(),
            last_error: None,
            loaded_once: false,
            layout: PrBrowserLayout::default(),
        }
    }

    pub fn reload(&mut self, root: &Path) {
        let prev_num = self.selected_pr().map(|p| p.number);
        self.details_cache.clear();
        self.last_error = None;
        self.loaded_once = true;
        match pr::list_prs(root, self.filter_tab) {
            Ok(list) => {
                self.prs = list;
                self.rebuild_filter();
                if let Some(num) = prev_num {
                    if let Some(pos) = self
                        .visible_indices
                        .iter()
                        .position(|&i| self.prs[i].number == num)
                    {
                        self.selected = pos;
                    } else {
                        self.selected = self
                            .selected
                            .min(self.visible_indices.len().saturating_sub(1));
                    }
                } else {
                    self.selected = 0;
                }
                self.selected_file = 0;
                self.files_scroll = 0;
                self.ensure_details(root);
            }
            Err(err) => {
                self.prs.clear();
                self.visible_indices.clear();
                self.selected = 0;
                self.last_error = Some(err);
            }
        }
    }

    pub fn switch_filter_tab(&mut self, tab: PrFilter, root: Option<&Path>) {
        if self.filter_tab != tab {
            self.filter_tab = tab;
            self.selected = 0;
            self.scroll = 0;
            self.selected_file = 0;
            self.files_scroll = 0;
            if let Some(r) = root {
                self.reload(r);
            }
        }
    }

    pub fn set_search_filter(&mut self, query: &str, root: Option<&Path>) {
        self.search_filter = query.to_string();
        self.rebuild_filter();
        self.selected = 0;
        self.scroll = 0;
        self.selected_file = 0;
        self.files_scroll = 0;
        if let Some(r) = root {
            self.ensure_details(r);
        }
    }

    pub fn rebuild_filter(&mut self) {
        self.visible_indices.clear();
        for (i, p) in self.prs.iter().enumerate() {
            let num_str = format!("#{}", p.number);
            let labels_joined = p.labels.join(" ");
            if fuzzy_matches_fields(
                &self.search_filter,
                &[
                    &num_str,
                    &p.title,
                    &p.author,
                    &p.head_ref,
                    &p.base_ref,
                    &labels_joined,
                ],
            ) {
                self.visible_indices.push(i);
            }
        }
    }

    pub fn selected_pr(&self) -> Option<&PrSummary> {
        let &idx = self.visible_indices.get(self.selected)?;
        self.prs.get(idx)
    }

    pub fn selected_details(&self) -> Option<&PrDetails> {
        let pr = self.selected_pr()?;
        self.details_cache.get(&pr.number)
    }

    pub fn selected_file_path(&self) -> Option<String> {
        self.selected_details()
            .and_then(|d| d.files.get(self.selected_file))
            .map(|f| f.path.clone())
    }

    pub fn ensure_details(&mut self, root: &Path) {
        let Some(num) = self.selected_pr().map(|p| p.number) else {
            return;
        };
        if let std::collections::hash_map::Entry::Vacant(e) = self.details_cache.entry(num) {
            if let Ok(det) = pr::fetch_pr_details(root, num) {
                e.insert(det);
            }
        }
    }

    pub fn move_selection(&mut self, delta: isize, root: Option<&Path>) {
        match self.focus {
            PrBrowserFocus::List => {
                if self.visible_indices.is_empty() {
                    return;
                }
                let next = (self.selected as isize + delta)
                    .clamp(0, self.visible_indices.len() as isize - 1)
                    as usize;
                if next != self.selected {
                    self.selected = next;
                    self.selected_file = 0;
                    self.files_scroll = 0;
                    if let Some(r) = root {
                        self.ensure_details(r);
                    }
                }
            }
            PrBrowserFocus::Files => {
                let count = self.selected_details().map(|d| d.files.len()).unwrap_or(0);
                if count == 0 {
                    return;
                }
                self.selected_file =
                    (self.selected_file as isize + delta).clamp(0, count as isize - 1) as usize;
            }
        }
    }

    pub fn toggle_focus(&mut self) {
        self.focus = match self.focus {
            PrBrowserFocus::List => {
                if self
                    .selected_details()
                    .is_some_and(|d| !d.files.is_empty())
                {
                    PrBrowserFocus::Files
                } else {
                    PrBrowserFocus::List
                }
            }
            PrBrowserFocus::Files => PrBrowserFocus::List,
        };
    }

    pub fn click_at(&mut self, col: u16, row: u16, root: Option<&Path>) {
        if self.layout.list_body.contains(col, row) {
            self.focus = PrBrowserFocus::List;
            let idx = self.scroll + (row - self.layout.list_body.y) as usize;
            if idx < self.visible_indices.len() && idx != self.selected {
                self.selected = idx;
                self.selected_file = 0;
                self.files_scroll = 0;
                if let Some(r) = root {
                    self.ensure_details(r);
                }
            }
        } else if self.layout.files_rect.contains(col, row) {
            self.focus = PrBrowserFocus::Files;
            let idx = self.files_scroll + (row - self.layout.files_rect.y) as usize;
            let count = self.selected_details().map(|d| d.files.len()).unwrap_or(0);
            if idx < count {
                self.selected_file = idx;
            }
        }
    }

    pub fn render(&mut self, screen: &mut Screen, area: Rect, theme: &Theme) {
        if area.w < 24 || area.h < 6 {
            return;
        }
        screen.fill_rect(area, Style::default().bg(theme.bg));

        // 1-row PR filter tab strip at top of the workspace.
        let tab_bar = Rect::new(area.x, area.y, area.w, 1);
        let content = Rect::new(area.x, area.y + 1, area.w, area.h.saturating_sub(1));

        let left_w = ((content.w as usize) * 56 / 100)
            .clamp(38, content.w.saturating_sub(28).max(38) as usize) as u16;
        let right_w = content.w.saturating_sub(left_w);

        let list_box = Rect::new(content.x, content.y, left_w, content.h);
        let details_box = Rect::new(content.x + left_w, content.y, right_w, content.h);
        let list_body = Rect::new(
            list_box.x + 1,
            list_box.y + 1,
            list_box.w.saturating_sub(2),
            list_box.h.saturating_sub(2),
        );
        let details_body = Rect::new(
            details_box.x + 1,
            details_box.y + 1,
            details_box.w.saturating_sub(2),
            details_box.h.saturating_sub(2),
        );

        self.layout = PrBrowserLayout {
            list_body,
            files_rect: Rect::default(),
        };

        self.render_tab_bar(screen, tab_bar, theme);
        self.render_list_pane(screen, list_box, list_body, theme);
        self.render_details_pane(screen, details_box, details_body, theme);
    }

    fn render_tab_bar(&self, screen: &mut Screen, bar: Rect, theme: &Theme) {
        screen.fill_rect(bar, Style::default().bg(theme.bg_alt));
        let mut x = bar.x + 1;
        let max_x = bar.x + bar.w;

        let prefix = "PRs (gh) ";
        screen.put_str(
            x,
            bar.y,
            max_x.saturating_sub(x),
            prefix,
            Style::default().fg(theme.accent).bg(theme.bg_alt).bold(),
        );
        x += prefix.chars().count() as u16;

        for tab in PrFilter::ALL {
            let active = tab == self.filter_tab;
            let pill = if active {
                format!(" [{}] ", tab.label())
            } else {
                format!("  {}  ", tab.label())
            };
            let style = if active {
                Style::default().fg(theme.bg).bg(theme.accent).bold()
            } else {
                Style::default().fg(theme.fg_muted).bg(theme.bg_alt)
            };
            let w = pill.chars().count() as u16;
            if x + w <= max_x {
                screen.put_str(x, bar.y, w, &pill, style);
            }
            x += w + 1;
        }

        let hint = "f/[/]:filter  /:search  Enter:review  C:checkout  gx:web  R:reload";
        let hw = hint.chars().count() as u16;
        if x + hw + 2 <= max_x {
            screen.put_str(
                max_x - hw - 1,
                bar.y,
                hw,
                hint,
                Style::default().fg(theme.fg_dim).bg(theme.bg_alt),
            );
        }
    }

    fn render_list_pane(&mut self, screen: &mut Screen, box_rect: Rect, body: Rect, theme: &Theme) {
        let focused = self.focus == PrBrowserFocus::List;
        let border_fg = if focused {
            theme.border_focused
        } else {
            theme.border
        };
        let title = if self.search_filter.trim().is_empty() {
            format!(
                "Pull Requests · {} ({})",
                self.filter_tab.label(),
                self.visible_indices.len()
            )
        } else {
            format!(
                "Pull Requests · {} ({}/{}) [/{}]",
                self.filter_tab.label(),
                self.visible_indices.len(),
                self.prs.len(),
                self.search_filter.trim()
            )
        };
        screen.draw_box(
            box_rect,
            &title,
            Style::default().fg(border_fg).bg(theme.bg),
            Style::default()
                .fg(if focused { theme.accent } else { theme.fg_muted })
                .bg(theme.bg)
                .bold(),
        );

        if body.w < 4 || body.h == 0 {
            return;
        }

        if let Some(ref err) = self.last_error {
            screen.put_str(
                body.x + 1,
                body.y + 1,
                body.w.saturating_sub(2),
                "Unable to load Pull Requests from `gh`:",
                Style::default().fg(theme.error).bg(theme.bg).bold(),
            );
            for (i, line) in wrap_lines(err, body.w.saturating_sub(2) as usize)
                .into_iter()
                .take(body.h.saturating_sub(4) as usize)
                .enumerate()
            {
                screen.put_str(
                    body.x + 1,
                    body.y + 3 + i as u16,
                    body.w.saturating_sub(2),
                    &line,
                    Style::default().fg(theme.fg_muted).bg(theme.bg),
                );
            }
            return;
        }

        if self.visible_indices.is_empty() {
            let msg = if self.search_filter.trim().is_empty() {
                format!("No pull requests in '{}' — press f or ] to switch filter", self.filter_tab.label())
            } else {
                format!("No pull requests matching '/{}' (Esc to clear)", self.search_filter.trim())
            };
            screen.put_str(
                body.x + 1,
                body.y + 1,
                body.w.saturating_sub(2),
                &msg,
                Style::default().fg(theme.fg_muted).bg(theme.bg),
            );
            return;
        }

        let max_rows = body.h as usize;
        self.selected = self.selected.min(self.visible_indices.len() - 1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + max_rows {
            self.scroll = self.selected + 1 - max_rows;
        }

        for row_off in 0..max_rows {
            let vis_idx = self.scroll + row_off;
            let Some(&pr_idx) = self.visible_indices.get(vis_idx) else {
                break;
            };
            let pr = &self.prs[pr_idx];
            let y = body.y + row_off as u16;
            let is_sel = vis_idx == self.selected;
            let row_bg = if is_sel {
                if focused {
                    theme.bg_selected
                } else {
                    theme.bg_alt
                }
            } else {
                theme.bg
            };
            screen.fill_rect(Rect::new(body.x, y, body.w, 1), Style::default().bg(row_bg));

            let mut x = body.x + 1;
            let end_x = body.x + body.w;

            // CI indicator dot
            let ci_fg = match pr.check_state {
                PrCheckState::Success => theme.ok,
                PrCheckState::Failure => theme.error,
                PrCheckState::Pending => theme.warn,
                PrCheckState::Neutral => theme.fg_dim,
            };
            screen.put_str(x, y, 2, pr.check_state.icon(), Style::default().fg(ci_fg).bg(row_bg));
            x += 2;

            // Review / Draft badge
            let (badge, badge_fg) = if pr.is_draft {
                ("✎", theme.fg_muted)
            } else if pr.state == "MERGED" {
                ("❖", theme.accent)
            } else if pr.state == "CLOSED" {
                ("⊘", theme.error)
            } else {
                let fg = match pr.review_decision {
                    PrReviewDecision::Approved => theme.ok,
                    PrReviewDecision::ChangesRequested => theme.error,
                    PrReviewDecision::ReviewRequired => theme.warn,
                    PrReviewDecision::None => theme.fg_dim,
                };
                (pr.review_decision.badge(), fg)
            };
            screen.put_str(x, y, 2, badge, Style::default().fg(badge_fg).bg(row_bg));
            x += 2;

            // #number
            let num_s = format!("#{:<4} ", pr.number);
            let num_w = num_s.chars().count() as u16;
            screen.put_str(
                x,
                y,
                num_w,
                &num_s,
                Style::default().fg(theme.accent).bg(row_bg).bold(),
            );
            x += num_w;

            // Right metadata: @author +add/-del [◆N]
            let unres = self
                .details_cache
                .get(&pr.number)
                .map(PrDetails::unresolved_thread_count)
                .unwrap_or(0);
            let thread_part = if unres > 0 {
                format!(" ◆{unres}")
            } else {
                String::new()
            };
            let meta = format!(" @{} +{}/-{}{}", pr.author, pr.additions, pr.deletions, thread_part);
            let meta_w = (meta.chars().count() as u16).min(end_x.saturating_sub(x + 8));

            // Title fills remaining space
            let title_w = end_x.saturating_sub(x).saturating_sub(meta_w + 1);
            if title_w > 0 {
                let title_fg = if pr.is_draft {
                    theme.fg_muted
                } else {
                    theme.fg
                };
                let mut st = Style::default().fg(title_fg).bg(row_bg);
                if is_sel {
                    st = st.bold();
                }
                screen.put_str(x, y, title_w, &pr.title, st);
            }

            if meta_w > 0 {
                screen.put_str(
                    end_x.saturating_sub(meta_w + 1),
                    y,
                    meta_w,
                    &meta,
                    Style::default().fg(theme.fg_dim).bg(row_bg),
                );
            }
        }
    }

    fn render_details_pane(
        &mut self,
        screen: &mut Screen,
        box_rect: Rect,
        body: Rect,
        theme: &Theme,
    ) {
        let focused = self.focus == PrBrowserFocus::Files;
        let border_fg = if focused {
            theme.border_focused
        } else {
            theme.border
        };
        let pr_opt = self.selected_pr().cloned();
        let title = match &pr_opt {
            Some(p) => format!("PR #{} Preview", p.number),
            None => "PR Preview".to_string(),
        };
        screen.draw_box(
            box_rect,
            &title,
            Style::default().fg(border_fg).bg(theme.bg),
            Style::default()
                .fg(if focused { theme.accent } else { theme.fg_muted })
                .bg(theme.bg)
                .bold(),
        );

        let Some(pr) = pr_opt else {
            return;
        };
        if body.w < 8 || body.h < 4 {
            return;
        }

        let details = self.details_cache.get(&pr.number).cloned();
        let mut y = body.y;
        let max_y = body.y + body.h;
        let inner_w = body.w.saturating_sub(2);
        let x = body.x + 1;

        // Title line
        screen.put_str(
            x,
            y,
            inner_w,
            &format!("#{} {}", pr.number, pr.title),
            Style::default().fg(theme.fg).bg(theme.bg).bold(),
        );
        y += 1;
        if y >= max_y {
            return;
        }

        // Branch & Author line
        let branch_line = format!(
            "{} → {}   by @{}   updated {}",
            pr.head_ref,
            pr.base_ref,
            pr.author,
            format_short_timestamp(&pr.updated_at)
        );
        screen.put_str(
            x,
            y,
            inner_w,
            &branch_line,
            Style::default().fg(theme.accent).bg(theme.bg),
        );
        y += 1;
        if y >= max_y {
            return;
        }

        // State / Review / Stats / Labels strip
        let state_str = if pr.is_draft {
            "DRAFT"
        } else {
            pr.state.as_str()
        };
        let labels_str = if pr.labels.is_empty() {
            String::new()
        } else {
            format!("   [{}]", pr.labels.join(", "))
        };
        let stats_line = format!(
            "{} · {} · {} files (+{}/-{}){}",
            state_str,
            pr.review_decision.label(),
            pr.changed_files,
            pr.additions,
            pr.deletions,
            labels_str
        );
        let state_fg = match pr.review_decision {
            PrReviewDecision::Approved => theme.ok,
            PrReviewDecision::ChangesRequested => theme.error,
            _ => theme.fg_muted,
        };
        screen.put_str(x, y, inner_w, &stats_line, Style::default().fg(state_fg).bg(theme.bg));
        y += 1;
        if y >= max_y {
            return;
        }

        // CI Summary line
        let ci_summary = if let Some(ref d) = details {
            let failing: Vec<&str> = d
                .checks
                .iter()
                .filter(|c| c.state == PrCheckState::Failure)
                .map(|c| c.name.as_str())
                .take(3)
                .collect();
            if d.checks.is_empty() {
                "CI: no checks reported".to_string()
            } else if !failing.is_empty() {
                format!(
                    "CI: ✗ {}/{} failed ({})",
                    d.summary.checks_failed,
                    d.summary.checks_total,
                    failing.join(", ")
                )
            } else if d.summary.checks_pending > 0 {
                format!(
                    "CI: ◐ {} passed, {} pending",
                    d.summary.checks_passed, d.summary.checks_pending
                )
            } else {
                format!(
                    "CI: ● all {}/{} checks passed",
                    d.summary.checks_passed, d.summary.checks_total
                )
            }
        } else if pr.checks_total > 0 {
            format!(
                "CI: {} {}/{} passed, {} failed, {} pending",
                pr.check_state.icon(),
                pr.checks_passed,
                pr.checks_total,
                pr.checks_failed,
                pr.checks_pending
            )
        } else {
            "CI: —".to_string()
        };
        let ci_fg = match pr.check_state {
            PrCheckState::Success => theme.ok,
            PrCheckState::Failure => theme.error,
            PrCheckState::Pending => theme.warn,
            PrCheckState::Neutral => theme.fg_dim,
        };
        screen.put_str(x, y, inner_w, &ci_summary, Style::default().fg(ci_fg).bg(theme.bg));
        y += 1;
        if y >= max_y {
            return;
        }

        // Thread & Viewed progress line (when details available)
        if let Some(ref d) = details {
            let unres = d.unresolved_thread_count();
            let viewed = d.viewed_file_count();
            let progress = format!(
                "Review: {}/{} files viewed · {} unresolved thread{} · {} commit{}",
                viewed,
                d.files.len(),
                unres,
                if unres == 1 { "" } else { "s" },
                d.commits.len(),
                if d.commits.len() == 1 { "" } else { "s" }
            );
            screen.put_str(
                x,
                y,
                inner_w,
                &progress,
                Style::default()
                    .fg(if unres > 0 { theme.warn } else { theme.fg_muted })
                    .bg(theme.bg),
            );
            y += 1;
        }
        if y >= max_y {
            return;
        }

        // Divider
        let div = "─".repeat(inner_w as usize);
        screen.put_str(x, y, inner_w, &div, Style::default().fg(theme.border).bg(theme.bg));
        y += 1;
        if y >= max_y {
            return;
        }

        // Description excerpt (up to ~35% of remaining height)
        let rem_h = max_y.saturating_sub(y) as usize;
        let desc_budget = (rem_h / 3).clamp(3, 8);
        let desc_src = details
            .as_ref()
            .map(|d| d.summary.body.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(pr.body.as_str());
        if desc_src.trim().is_empty() {
            screen.put_str(
                x,
                y,
                inner_w,
                "(No description provided)",
                Style::default().fg(theme.fg_dim).bg(theme.bg),
            );
            y += 1;
        } else {
            for line in wrap_lines(desc_src, inner_w as usize)
                .into_iter()
                .take(desc_budget)
            {
                if y >= max_y {
                    break;
                }
                screen.put_str(x, y, inner_w, &line, Style::default().fg(theme.fg).bg(theme.bg));
                y += 1;
            }
        }

        if y + 2 >= max_y {
            return;
        }
        y += 1;

        // Changed files selectable list
        let Some(ref det) = details else {
            screen.put_str(
                x,
                y,
                inner_w,
                "Press Enter to open PR Review Workspace",
                Style::default().fg(theme.fg_dim).bg(theme.bg),
            );
            return;
        };

        let files_hdr = format!(
            "Changed Files ({})  [Tab/l: focus files, Enter: jump to diff]",
            det.files.len()
        );
        screen.put_str(
            x,
            y,
            inner_w,
            &files_hdr,
            Style::default()
                .fg(if focused { theme.accent } else { theme.fg_muted })
                .bg(theme.bg)
                .bold(),
        );
        y += 1;

        let files_h = max_y.saturating_sub(y);
        if files_h == 0 {
            return;
        }
        self.layout.files_rect = Rect::new(x, y, inner_w, files_h);

        let max_rows = files_h as usize;
        if !det.files.is_empty() {
            self.selected_file = self.selected_file.min(det.files.len() - 1);
            if self.selected_file < self.files_scroll {
                self.files_scroll = self.selected_file;
            } else if self.selected_file >= self.files_scroll + max_rows {
                self.files_scroll = self.selected_file + 1 - max_rows;
            }
        }

        for row_off in 0..max_rows {
            let idx = self.files_scroll + row_off;
            let Some(f) = det.files.get(idx) else {
                break;
            };
            let ry = y + row_off as u16;
            let is_sel = focused && idx == self.selected_file;
            let row_bg = if is_sel { theme.bg_selected } else { theme.bg };
            screen.fill_rect(Rect::new(x, ry, inner_w, 1), Style::default().bg(row_bg));

            let unres = det.unresolved_threads_for_file(&f.path);
            let thread_tag = if unres > 0 {
                format!(" ◆{unres}")
            } else {
                String::new()
            };
            let stat_str = format!(" +{}/-{}{}", f.additions, f.deletions, thread_tag);
            let stat_w = (stat_str.chars().count() as u16).min(inner_w / 3);

            let prefix = format!("{} {} ", f.viewed_state.checkbox(), f.status.code());
            let prefix_w = prefix.chars().count() as u16;
            let st_fg = match f.status {
                FileStatus::Added => theme.ok,
                FileStatus::Deleted => theme.error,
                FileStatus::Modified | FileStatus::Renamed => theme.warn,
                _ => theme.fg_muted,
            };
            screen.put_str(x, ry, prefix_w, &prefix, Style::default().fg(st_fg).bg(row_bg));

            let path_w = inner_w.saturating_sub(prefix_w + stat_w);
            screen.put_str(
                x + prefix_w,
                ry,
                path_w,
                &f.path,
                Style::default()
                    .fg(if is_sel { theme.fg } else { theme.fg_muted })
                    .bg(row_bg),
            );
            if stat_w > 0 {
                screen.put_str(
                    x + inner_w.saturating_sub(stat_w),
                    ry,
                    stat_w,
                    &stat_str,
                    Style::default().fg(theme.fg_dim).bg(row_bg),
                );
            }
        }
    }
}

/// Wrap each line to `max_width` columns, breaking after spaces and keeping indentation.
pub fn wrap_lines(text: &str, max_width: usize) -> Vec<String> {
    let w = max_width.max(8);
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let expanded = raw_line.replace('\t', "    ");
        let chars: Vec<char> = expanded.trim_end().chars().collect();
        let mut rest = chars.as_slice();
        while rest.len() > w {
            let indent = rest.iter().take_while(|&&c| c == ' ').count();
            let cut = rest[..=w]
                .iter()
                .rposition(|&c| c == ' ')
                .filter(|&i| i > indent)
                .map_or(w, |i| i + 1);
            out.push(rest[..cut].iter().collect());
            rest = &rest[cut..];
        }
        out.push(rest.iter().collect());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_lines_keeps_indent_with_a_long_token() {
        assert_eq!(wrap_lines("    abcdefghij", 10), ["    abcdef", "ghij"]);
    }

    #[test]
    fn wrap_lines_adds_no_blank_row_for_trailing_spaces() {
        assert_eq!(wrap_lines("abcdefghij ", 10), ["abcdefghij"]);
        assert_eq!(wrap_lines("abcdefgh      ", 10), ["abcdefgh"]);
    }

    #[test]
    fn wrap_lines_breaks_after_spaces_and_keeps_blank_lines() {
        assert_eq!(
            wrap_lines("  one two three\n\nfour", 10),
            ["  one two ", "three", "", "four"]
        );
    }
}
